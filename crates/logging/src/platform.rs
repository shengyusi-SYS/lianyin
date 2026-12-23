//! Platform output stays independent of Bevy and can be installed before its App.
#[cfg(target_os = "android")]
pub(crate) use android::AndroidWriter;

#[cfg(target_os = "android")]
mod android {
    use android_log_sys::{__android_log_write, LogPriority};
    use std::{
        ffi::CString,
        io::{self, Write},
    };
    use tracing::{Level, Metadata};
    use tracing_subscriber::fmt::MakeWriter;

    pub(crate) struct AndroidWriter;
    pub(crate) struct Record {
        priority: LogPriority,
        tag: CString,
        bytes: Vec<u8>,
    }
    fn cstring(bytes: &[u8]) -> CString {
        CString::new(bytes.iter().copied().filter(|byte| *byte != 0).collect::<Vec<_>>())
            .expect("interior NUL bytes were removed")
    }
    impl<'a> MakeWriter<'a> for AndroidWriter {
        type Writer = Record;
        fn make_writer(&'a self) -> Record {
            Record {
                priority: LogPriority::INFO,
                tag: cstring(b"lianyin"),
                bytes: Vec::new(),
            }
        }
        fn make_writer_for(&'a self, metadata: &Metadata<'_>) -> Record {
            let priority = match *metadata.level() {
                Level::ERROR => LogPriority::ERROR,
                Level::WARN => LogPriority::WARN,
                Level::INFO => LogPriority::INFO,
                Level::DEBUG => LogPriority::DEBUG,
                Level::TRACE => LogPriority::VERBOSE,
            };
            Record {
                priority,
                tag: cstring(metadata.target().as_bytes()),
                bytes: Vec::new(),
            }
        }
    }
    impl Write for Record {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl Drop for Record {
        fn drop(&mut self) {
            // Each formatted event is submitted once; retain embedded newlines.
            let message = cstring(&self.bytes);
            // SAFETY: liblog is available before Android app construction. Both
            // C strings remain alive for the call and priority is a valid enum.
            unsafe {
                __android_log_write(self.priority as i32, self.tag.as_ptr(), message.as_ptr());
            }
        }
    }
}
