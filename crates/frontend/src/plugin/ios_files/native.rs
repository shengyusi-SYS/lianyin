//! UIKit owns selection/sharing. Only completed copies cross into the library.
use anyhow::{Context, Result};
use bevy::window::RawHandleWrapper;
use block2::RcBlock;
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, Bool, ProtocolObject},
};
use objc2_foundation::{
    NSArray, NSError, NSFileCoordinator, NSFileCoordinatorReadingOptions, NSObject, NSObjectProtocol, NSString, NSURL,
};
use objc2_ui_kit::{
    UIActivityType, UIActivityViewController, UIDocumentPickerDelegate, UIDocumentPickerViewController,
    UIViewController,
};
use raw_window_handle::RawWindowHandle;
use std::{
    cell::RefCell,
    ffi::CStr,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use tokio::sync::oneshot;

use super::copy::{ImportOutcome, copy_file, copy_selected};

static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);
enum Completion {
    Pick(oneshot::Sender<Result<Vec<Retained<NSURL>>>>),
    Share {
        sender: oneshot::Sender<Result<bool>>,
        _files: tempfile::TempDir,
    },
}
struct Session {
    id: u64,
    controller: Retained<UIViewController>,
    _delegate: Option<Retained<PickerDelegate>>,
    _window: RawHandleWrapper,
    completion: Completion,
}
thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
}

// Normal callbacks take the session first. Cancellation releases only this
// request's sheet; it cannot dismiss a newer file action or an authentication UI.
struct RequestGuard(u64);
impl Drop for RequestGuard {
    fn drop(&mut self) {
        let id = self.0;
        dispatch2::DispatchQueue::main().exec_async(move || {
            if let Some(session) = take_session(id) {
                let controller = session.controller.clone();
                let retained = RefCell::new(Some(session));
                let completed = RcBlock::new(move || {
                    retained.borrow_mut().take();
                });
                // A cancelled future can precede UIKit dismissal. Keep both
                // the delegate and export files until the native UI has left.
                controller.dismissViewControllerAnimated_completion(false, Some(&completed));
            }
        });
    }
}
define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = u64]
    struct PickerDelegate;
    unsafe impl NSObjectProtocol for PickerDelegate {}
    unsafe impl UIDocumentPickerDelegate for PickerDelegate {
        #[unsafe(method(documentPicker:didPickDocumentsAtURLs:))]
        fn selected(&self, _controller: &UIDocumentPickerViewController, urls: &NSArray<NSURL>) {
            selected(*self.ivars(), urls.iter().collect());
        }
        #[unsafe(method(documentPickerWasCancelled:))]
        fn cancelled(&self, _controller: &UIDocumentPickerViewController) {
            selected(*self.ivars(), Vec::new());
        }
    }
);
fn take_session(id: u64) -> Option<Session> {
    SESSION.with_borrow_mut(|session| {
        if session.as_ref().is_some_and(|session| session.id == id) {
            session.take()
        } else {
            None
        }
    })
}
fn selected(id: u64, urls: Vec<Retained<NSURL>>) {
    // Drop the retained delegate after its Objective-C callback has returned.
    dispatch2::DispatchQueue::main().exec_async(move || {
        if let Some(Session {
            completion: Completion::Pick(sender),
            ..
        }) = take_session(id)
        {
            let _ = sender.send(Ok(urls));
        }
    });
}
fn presenter(handle: &RawHandleWrapper) -> Result<Retained<UIViewController>> {
    anyhow::ensure!(
        SESSION.with_borrow(Option::is_none),
        "A system file action is already open"
    );
    let RawWindowHandle::UiKit(handle) = handle.get_window_handle() else {
        anyhow::bail!("The application window is unavailable");
    };
    let pointer = handle
        .ui_view_controller
        .context("The application controller is unavailable")?;
    // SAFETY: main queue; RawHandleWrapper retains this window while borrowed.
    let controller = unsafe { Retained::retain(pointer.cast::<UIViewController>().as_ptr()) }
        .context("The application controller is unavailable")?;
    anyhow::ensure!(
        controller.presentedViewController().is_none(),
        "Another system sheet is open"
    );
    Ok(controller)
}
async fn pick_audio(handle: RawHandleWrapper) -> Result<Vec<Retained<NSURL>>> {
    let id = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
    let _request = RequestGuard(id);
    let (sender, receiver) = oneshot::channel();
    dispatch2::DispatchQueue::main().exec_async(move || {
        let start = || -> Result<_> {
            let main = MainThreadMarker::new().context("Document picker requires the main thread")?;
            let root = presenter(&handle)?;
            let types = NSArray::from_slice(&[unsafe { objc2_uniform_type_identifiers::UTTypeAudio }]);
            let controller = UIDocumentPickerViewController::initForOpeningContentTypes_asCopy(
                UIDocumentPickerViewController::alloc(main),
                &types,
                true,
            );
            controller.setAllowsMultipleSelection(true);
            let delegate = PickerDelegate::alloc(main).set_ivars(id);
            let delegate: Retained<PickerDelegate> = unsafe { msg_send![super(delegate), init] };
            controller.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            Ok((root, controller, delegate))
        };
        match start() {
            Ok((root, controller, delegate)) => {
                SESSION.with_borrow_mut(|session| {
                    *session = Some(Session {
                        id,
                        controller: controller.clone().into_super(),
                        _delegate: Some(delegate),
                        _window: handle,
                        completion: Completion::Pick(sender),
                    })
                });
                root.presentViewController_animated_completion(&controller, true, None);
            }
            Err(error) => {
                let _ = sender.send(Err(error));
            }
        }
    });
    receiver.await.context("Document picker closed")?
}
pub(crate) async fn import_audio(handle: RawHandleWrapper) -> Result<ImportOutcome> {
    let urls = pick_audio(handle).await?;
    tokio::task::spawn_blocking(move || {
        let directory = lianyin_share::ios_media_dir()?;
        Ok(copy_selected(urls, &directory, |url, directory| {
            coordinated_copy(&url, directory)
        }))
    })
    .await
    .context("File import worker stopped")?
}
struct ScopedAccess<'a> {
    url: &'a NSURL,
    accessed: bool,
}
impl Drop for ScopedAccess<'_> {
    fn drop(&mut self) {
        if self.accessed {
            unsafe {
                self.url.stopAccessingSecurityScopedResource();
            }
        }
    }
}
fn url_path(url: &NSURL) -> PathBuf {
    // NSURL remains alive while its file-system representation is copied.
    let bytes = unsafe { CStr::from_ptr(url.fileSystemRepresentation().as_ptr()) }.to_bytes();
    PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
}
fn coordinated_copy(url: &NSURL, directory: &Path) -> Result<PathBuf> {
    let _access = ScopedAccess {
        url,
        accessed: unsafe { url.startAccessingSecurityScopedResource() },
    };
    let coordinator = NSFileCoordinator::initWithFilePresenter(NSFileCoordinator::alloc(), None);
    let name = url_path(url);
    let result = RefCell::new(None);
    let block = RcBlock::new(|actual: std::ptr::NonNull<NSURL>| {
        // NSFileCoordinator grants access during this synchronous accessor.
        *result.borrow_mut() = Some(copy_file(&url_path(unsafe { actual.as_ref() }), &name, directory));
    });
    let mut error = None;
    coordinator.coordinateReadingItemAtURL_options_error_byAccessor(
        url,
        NSFileCoordinatorReadingOptions::WithoutChanges,
        Some(&mut error),
        &block,
    );
    drop(block);
    anyhow::ensure!(error.is_none(), "The selected file could not be read");
    result.into_inner().context("The selected file was not provided")?
}
/// Keep the generated artifact alive until the system finishes delivery.
pub(crate) async fn share_file(handle: RawHandleWrapper, files: tempfile::TempDir, path: PathBuf) -> Result<bool> {
    let id = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
    let _request = RequestGuard(id);
    let (sender, receiver) = oneshot::channel();
    dispatch2::DispatchQueue::main().exec_async(move || {
        let start = || -> Result<_> {
            let main = MainThreadMarker::new().context("System sharing requires the main thread")?;
            let root = presenter(&handle)?;
            let url = NSURL::fileURLWithPath(&NSString::from_str(path.to_str().context("Invalid export path")?));
            let items = NSArray::<AnyObject>::from_slice(&[url.as_ref()]);
            // NSURL is an explicitly supported UIActivity item.
            let controller = unsafe {
                UIActivityViewController::initWithActivityItems_applicationActivities(
                    UIActivityViewController::alloc(main),
                    &items,
                    None,
                )
            };
            let completion = RcBlock::new(
                move |_activity: *mut UIActivityType, done: Bool, _items: *mut NSArray, error: *mut NSError| {
                    let result = if error.is_null() {
                        Ok(done.as_bool())
                    } else {
                        Err(anyhow::anyhow!("System export failed"))
                    };
                    dispatch2::DispatchQueue::main().exec_async(move || {
                        if let Some(Session {
                            completion: Completion::Share { sender, .. },
                            ..
                        }) = take_session(id)
                        {
                            let _ = sender.send(result);
                        }
                    });
                },
            );
            unsafe {
                controller.setCompletionWithItemsHandler(RcBlock::as_ptr(&completion));
            }
            if let Some(popover) = controller.popoverPresentationController() {
                let view = root.view().context("The application view is unavailable")?;
                popover.setSourceView(Some(&view));
                popover.setSourceRect(view.bounds());
            }
            Ok((root, controller))
        };
        match start() {
            Ok((root, controller)) => {
                SESSION.with_borrow_mut(|session| {
                    *session = Some(Session {
                        id,
                        controller: controller.clone().into_super(),
                        _delegate: None,
                        _window: handle,
                        completion: Completion::Share { sender, _files: files },
                    })
                });
                root.presentViewController_animated_completion(&controller, true, None);
            }
            Err(error) => {
                let _ = sender.send(Err(error));
            }
        }
    });
    receiver.await.context("System sharing closed")?
}
