//! Explorer can invoke an open command once per file. Its DropTarget verb
//! supplies the original ordered selection as one IDataObject instead.
use std::{cell::RefCell, ffi::c_void, path::PathBuf};

use lianyin_share::frontend_wake::ForegroundActivation;
use windows::{
    Win32::{
        Foundation::{CLASS_E_NOAGGREGATION, E_POINTER, HANDLE, POINTL},
        System::{
            Com::{
                CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, COWAIT_DEFAULT, CoInitializeEx, CoRegisterClassObject,
                CoRevokeClassObject, CoTaskMemFree, CoUninitialize, CoWaitForMultipleHandles, IClassFactory,
                IClassFactory_Impl, IDataObject, REGCLS_SINGLEUSE,
            },
            Ole::{DROPEFFECT, DROPEFFECT_COPY, IDropTarget, IDropTarget_Impl},
            SystemServices::MODIFIERKEYS_FLAGS,
            Threading::{CreateEventW, SetEvent},
        },
        UI::Shell::{IShellItemArray, SHCreateShellItemArrayFromDataObject, SIGDN_FILESYSPATH},
    },
    core::{BOOL, ComObject, GUID, IUnknown, IUnknownImpl, Owned, Ref, Result, implement},
};

// Registered by the per-user installer. COM appends -Embedding to LocalServer32.
const OPEN_AUDIO: GUID = GUID::from_u128(0x994d8882_d69b_4d05_9db2_dacbe550d89a);

pub(super) fn receive() -> Result<Option<ForegroundActivation>> {
    // One apartment and one selection, both finished before the normal GUI
    // or the single-instance handoff starts. COM pumps calls during the wait.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let result = receive_in_apartment();
        CoUninitialize();
        result
    }
}

fn receive_in_apartment() -> Result<Option<ForegroundActivation>> {
    // SAFETY: the factory and its event outlive registration and the entire
    // synchronous dispatch. Bound the wait if the initiating shell goes away.
    unsafe {
        let receiver = ComObject::new(Selection {
            done: Owned::new(CreateEventW(None, false, false, None)?),
            batch: RefCell::default(),
        });
        let factory: IClassFactory = receiver.to_interface();
        let cookie = CoRegisterClassObject(&OPEN_AUDIO, &factory, CLSCTX_LOCAL_SERVER, REGCLS_SINGLEUSE)?;
        let wait = CoWaitForMultipleHandles(COWAIT_DEFAULT.0 as u32, 30_000, &[*receiver.done]);
        let _ = CoRevokeClassObject(cookie);
        wait?;
        Ok(receiver.batch.take())
    }
}

#[implement(IClassFactory, IDropTarget)]
struct Selection {
    done: Owned<HANDLE>,
    batch: RefCell<Option<ForegroundActivation>>,
}

impl IClassFactory_Impl for Selection_Impl {
    fn CreateInstance(&self, outer: Ref<IUnknown>, iid: *const GUID, object: *mut *mut c_void) -> Result<()> {
        if !outer.is_null() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        // SAFETY: standard IClassFactory and IUnknown use the same IID and output pointer.
        unsafe { self.QueryInterface(iid, object).ok() }
    }

    fn LockServer(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
}

impl IDropTarget_Impl for Selection_Impl {
    fn DragEnter(
        &self,
        _: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        self.DragOver(keys, point, effect)
    }

    fn DragOver(&self, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        // SAFETY: IDropTarget provides an in/out effect. Never request a file move.
        *unsafe { effect.as_mut() }.ok_or(E_POINTER)? &= DROPEFFECT_COPY;
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        // Cancelled before delivery. No GUI needs to open.
        self.finish()
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        self.DragOver(keys, point, effect)?;
        let mut batch = data.ok().and_then(selection).unwrap_or_default();
        if batch.is_window_only() {
            batch.skipped_files = 1;
        }
        self.batch.replace(Some(batch));
        self.finish()
    }
}

impl Selection {
    fn finish(&self) -> Result<()> {
        // SAFETY: done is owned by this live COM object.
        unsafe { SetEvent(*self.done) }
    }
}

fn selection(data: &IDataObject) -> Result<ForegroundActivation> {
    // SAFETY: the shell owns the array. Each GetDisplayName result is freed
    // with the COM allocator before leaving the iteration.
    let items: IShellItemArray = unsafe { SHCreateShellItemArrayFromDataObject(data)? };
    let mut batch = ForegroundActivation::default();
    for index in 0..unsafe { items.GetCount()? } {
        let path = unsafe {
            items
                .GetItemAt(index)
                .and_then(|item| item.GetDisplayName(SIGDN_FILESYSPATH))
                .ok()
                .and_then(|name| {
                    let path = name.to_string().ok();
                    CoTaskMemFree(Some(name.0.cast()));
                    path
                })
        };
        match path {
            Some(path) => batch.files.push(PathBuf::from(path)),
            None => batch.skipped_files += 1,
        }
    }
    Ok(batch)
}
