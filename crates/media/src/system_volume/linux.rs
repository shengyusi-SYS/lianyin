use super::VolumeControl;
use anyhow::Result;
use std::cell::Cell;
use std::ffi::CString;
use std::os::raw::{c_char, c_int, c_uint, c_void};
use std::ptr;
use std::time::{Duration, Instant};

// PulseAudio 类型定义
type PaContext = c_void;
type PaMainloop = c_void;
type PaMainloopApi = c_void;
type PaOperation = c_void;
type PaCvolume = c_void;

const PA_CONTEXT_READY: c_int = 4;
const PA_CONTEXT_NOAUTOSPAWN: c_int = 1;
const PA_VOLUME_NORM: c_uint = 0x10000;

#[link(name = "pulse")]
unsafe extern "C" {
    fn pa_mainloop_new() -> *mut PaMainloop;
    fn pa_mainloop_free(m: *mut PaMainloop);
    fn pa_mainloop_get_api(m: *mut PaMainloop) -> *mut PaMainloopApi;
    fn pa_mainloop_iterate(m: *mut PaMainloop, block: c_int, retval: *mut c_int) -> c_int;

    fn pa_context_new(api: *mut PaMainloopApi, name: *const c_char) -> *mut PaContext;
    fn pa_context_connect(c: *mut PaContext, server: *const c_char, flags: c_int, api: *const c_void) -> c_int;
    fn pa_context_disconnect(c: *mut PaContext);
    fn pa_context_unref(c: *mut PaContext);
    fn pa_context_get_state(c: *mut PaContext) -> c_int;

    fn pa_context_get_sink_info_by_name(
        c: *mut PaContext,
        name: *const c_char,
        cb: extern "C" fn(*mut PaContext, *const SinkInfo, c_int, *mut c_void),
        userdata: *mut c_void,
    ) -> *mut PaOperation;

    fn pa_context_set_sink_volume_by_name(
        c: *mut PaContext,
        name: *const c_char,
        volume: *const PaCvolume,
        cb: extern "C" fn(*mut PaContext, c_int, *mut c_void),
        userdata: *mut c_void,
    ) -> *mut PaOperation;

    fn pa_context_set_sink_mute_by_name(
        c: *mut PaContext,
        name: *const c_char,
        mute: c_int,
        cb: extern "C" fn(*mut PaContext, c_int, *mut c_void),
        userdata: *mut c_void,
    ) -> *mut PaOperation;

    fn pa_operation_unref(o: *mut PaOperation);
    fn pa_operation_cancel(o: *mut PaOperation);
    fn pa_operation_get_state(o: *const PaOperation) -> c_int;
}

// Prefix of pa_sink_info through mute, in the exact public C ABI order.
// Only trailing fields may be omitted. Keep the ABI regression test alongside it.
#[repr(C)]
struct SinkInfo {
    name: *const c_char,
    index: c_uint,
    description: *const c_char,
    sample_spec: SampleSpec,
    channel_map: ChannelMap,
    owner_module: c_uint,
    volume: CVolume,
    mute: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CVolume {
    channels: u8,
    values: [c_uint; 32],
}

#[repr(C)]
struct SampleSpec {
    format: c_int,
    rate: u32,
    channels: u8,
}

#[repr(C)]
struct ChannelMap {
    channels: u8,
    map: [c_int; 32],
}

// One deadline covers connection and operation. Nonblocking iterations ensure
// an unresponsive server cannot trap a device-enumeration actor indefinitely.
const QUERY_TIMEOUT: Duration = Duration::from_millis(250);

struct PulseContext {
    context: *mut PaContext,
    mainloop: *mut PaMainloop,
    deadline: Instant,
}

impl Drop for PulseContext {
    fn drop(&mut self) {
        // SAFETY: both pointers are created together and exclusively owned here.
        unsafe {
            pa_context_disconnect(self.context);
            pa_context_unref(self.context);
            pa_mainloop_free(self.mainloop);
        }
    }
}

struct Operation(*mut PaOperation);

impl Operation {
    fn new(ptr: *mut PaOperation) -> Result<Self> {
        anyhow::ensure!(!ptr.is_null(), "PulseAudio did not create the operation");
        Ok(Self(ptr))
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        // Cancel before callback userdata leaves scope, including on timeout.
        // PulseAudio cancellation suppresses all subsequent callbacks.
        unsafe {
            pa_operation_cancel(self.0);
            pa_operation_unref(self.0);
        }
    }
}

fn wait_until<T>(deadline: Instant, mut step: impl FnMut() -> Result<Option<T>>) -> Result<T> {
    loop {
        anyhow::ensure!(Instant::now() < deadline, "PulseAudio operation timed out");
        if let Some(value) = step()? {
            return Ok(value);
        }
        std::thread::sleep(Duration::from_millis(1).min(deadline.saturating_duration_since(Instant::now())));
    }
}

impl PulseContext {
    fn connect() -> Result<Self> {
        let deadline = Instant::now() + QUERY_TIMEOUT;
        // SAFETY: pointers are checked before use; the guard owns all resources
        // before any fallible connection/iteration work takes place.
        unsafe {
            let mainloop = pa_mainloop_new();
            anyhow::ensure!(!mainloop.is_null(), "Failed to create PulseAudio mainloop");
            let context = pa_context_new(pa_mainloop_get_api(mainloop), c"lianyin".as_ptr());
            if context.is_null() {
                pa_mainloop_free(mainloop);
                anyhow::bail!("Failed to create PulseAudio context");
            }
            let guard = Self {
                context,
                mainloop,
                deadline,
            };
            anyhow::ensure!(
                // Autospawn may synchronously wait for a daemon process. Device
                // polling must fail promptly when no audio server is running.
                pa_context_connect(context, ptr::null(), PA_CONTEXT_NOAUTOSPAWN, ptr::null()) >= 0,
                "Failed to connect to PulseAudio"
            );
            wait_until(deadline, || {
                guard.iterate()?;
                Ok((pa_context_get_state(context) == PA_CONTEXT_READY).then_some(()))
            })?;
            Ok(guard)
        }
    }

    fn iterate(&self) -> Result<()> {
        // Never use block=1: it would bypass the deadline when the server stalls.
        unsafe {
            anyhow::ensure!(
                pa_mainloop_iterate(self.mainloop, 0, ptr::null_mut()) >= 0,
                "PulseAudio mainloop failed"
            );
            anyhow::ensure!(
                pa_context_get_state(self.context) <= PA_CONTEXT_READY,
                "PulseAudio connection failed"
            );
        }
        Ok(())
    }

    fn finish<T>(&self, operation: *mut PaOperation, state: &Cell<Option<Result<T>>>) -> Result<T> {
        let _operation = Operation::new(operation)?;
        wait_until(self.deadline, || {
            self.iterate()?;
            if let Some(result) = state.take() {
                return result.map(Some);
            }
            anyhow::ensure!(
                unsafe { pa_operation_get_state(operation) } == 0,
                "PulseAudio operation ended without a result"
            );
            Ok(None)
        })
    }
}

#[derive(Clone, Copy, Debug)]
struct SinkState {
    volume: f32,
    muted: bool,
}

type SinkResult = Cell<Option<Result<SinkState>>>;
type SetResult = Cell<Option<Result<()>>>;

extern "C" fn sink_info_cb(_context: *mut PaContext, info: *const SinkInfo, eol: c_int, userdata: *mut c_void) {
    // SAFETY: userdata points to a stack Cell kept alive until operation cancel;
    // callbacks execute synchronously on this same thread during iterate().
    let state = unsafe { &*(userdata.cast::<SinkResult>()) };
    let result = if eol != 0 || info.is_null() {
        Err(anyhow::anyhow!("PulseAudio sink lookup ended without data"))
    } else {
        // SAFETY: PulseAudio supplies a valid pa_sink_info for an item callback.
        let info = unsafe { &*info };
        if info.volume.channels == 0 || info.volume.channels > 32 {
            Err(anyhow::anyhow!("PulseAudio sink has invalid channels"))
        } else {
            Ok(SinkState {
                volume: info.volume.values[0] as f32 / PA_VOLUME_NORM as f32,
                muted: info.mute != 0,
            })
        }
    };
    // A terminal callback may follow the item in the same iterate(). Preserve it.
    let previous = state.take();
    state.set(previous.or(Some(result)));
}

extern "C" fn success_cb(_context: *mut PaContext, success: c_int, userdata: *mut c_void) {
    let state = unsafe { &*(userdata.cast::<SetResult>()) };
    state.set(Some(if success != 0 {
        Ok(())
    } else {
        Err(anyhow::anyhow!("PulseAudio rejected the volume operation"))
    }));
}

pub struct LinuxVolumeController {
    device_id: String,
    native_device_id: String,
    sink_name: CString,
}

impl LinuxVolumeController {
    pub fn new(cpal_device_id: &str, native_device_id: Option<&str>) -> Result<Self> {
        let sink = native_device_id.unwrap_or("@DEFAULT_SINK@");
        Ok(Self {
            device_id: cpal_device_id.to_string(),
            native_device_id: sink.to_string(),
            sink_name: CString::new(sink)?,
        })
    }

    fn sink_state(&self) -> Result<SinkState> {
        let pulse = PulseContext::connect()?;
        let state = SinkResult::new(None);
        let operation = unsafe {
            pa_context_get_sink_info_by_name(
                pulse.context,
                self.sink_name.as_ptr(),
                sink_info_cb,
                (&state as *const SinkResult).cast_mut().cast(),
            )
        };
        pulse.finish(operation, &state)
    }
}

impl VolumeControl for LinuxVolumeController {
    fn get_master_volume(&self) -> Result<f32> {
        Ok(self.sink_state()?.volume)
    }

    fn is_muted(&self) -> Result<bool> {
        Ok(self.sink_state()?.muted)
    }

    fn set_master_volume(&self, level: f32) -> Result<()> {
        let pulse = PulseContext::connect()?;
        let pa_volume = (level.clamp(0.0, 1.0) * PA_VOLUME_NORM as f32) as c_uint;
        let volume = CVolume {
            channels: 2,
            values: [pa_volume; 32],
        };
        let state = SetResult::new(None);
        let operation = unsafe {
            pa_context_set_sink_volume_by_name(
                pulse.context,
                self.sink_name.as_ptr(),
                (&volume as *const CVolume).cast(),
                success_cb,
                (&state as *const SetResult).cast_mut().cast(),
            )
        };
        pulse.finish(operation, &state)
    }

    fn set_mute(&self, mute: bool) -> Result<()> {
        let pulse = PulseContext::connect()?;
        let state = SetResult::new(None);
        let operation = unsafe {
            pa_context_set_sink_mute_by_name(
                pulse.context,
                self.sink_name.as_ptr(),
                i32::from(mute),
                success_cb,
                (&state as *const SetResult).cast_mut().cast(),
            )
        };
        pulse.finish(operation, &state)
    }

    fn device_id(&self) -> &str {
        &self.device_id
    }
    fn native_device_id(&self) -> &str {
        &self.native_device_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ABI contract independently checked with offsetof(pa_sink_info, ...) in
    // <pulse/introspect.h>; no audio server or device is accessed.
    #[test]
    #[cfg(target_pointer_width = "64")]
    fn sink_info_matches_pulse_abi() {
        assert_eq!(std::mem::offset_of!(SinkInfo, volume), 172);
        assert_eq!(std::mem::offset_of!(SinkInfo, mute), 304);
    }

    #[test]
    fn sink_callbacks_finish_empty_error_and_successful_queries() {
        for eol in [-1, 0, 1] {
            let state = SinkResult::new(None);
            sink_info_cb(
                ptr::null_mut(),
                ptr::null(),
                eol,
                (&state as *const SinkResult).cast_mut().cast(),
            );
            assert!(state.take().unwrap().is_err());
        }
        // All fields of this C prefix permit zero, including null pointers.
        let mut info: SinkInfo = unsafe { std::mem::zeroed() };
        info.volume.channels = 2;
        info.volume.values[0] = 32768;
        info.mute = 1;
        let state = SinkResult::new(None);
        let userdata = (&state as *const SinkResult).cast_mut().cast();
        sink_info_cb(ptr::null_mut(), &info, 0, userdata);
        sink_info_cb(ptr::null_mut(), ptr::null(), 1, userdata);
        let result = state.take().unwrap().unwrap();
        assert_eq!(result.volume, 0.5);
        assert!(result.muted);
    }

    #[test]
    fn query_deadline_and_errors_stop_waiting() {
        let mut steps = 0;
        let expired = wait_until(Instant::now(), || {
            steps += 1;
            Ok(Some(()))
        });
        assert!(expired.unwrap_err().to_string().contains("timed out"));
        assert_eq!(steps, 0);
        let failed: Result<()> = wait_until(Instant::now() + Duration::from_secs(1), || {
            anyhow::bail!("iteration failed")
        });
        assert_eq!(failed.unwrap_err().to_string(), "iteration failed");
        assert!(Operation::new(ptr::null_mut()).is_err());
    }

    #[test]
    fn volume_write_reports_callback_failure() {
        for success in [0, 1] {
            let state = SetResult::new(None);
            success_cb(ptr::null_mut(), success, (&state as *const SetResult).cast_mut().cast());
            assert_eq!(state.take().unwrap().is_ok(), success == 1);
        }
    }
}
