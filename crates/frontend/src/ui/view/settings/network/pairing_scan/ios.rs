//! UIKit owns presentation and AVFoundation owns the camera and QR decoding.

use std::{
    cell::RefCell,
    ptr::NonNull,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

use bevy::window::RawHandleWrapper;
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, Bool, ProtocolObject},
    sel,
};
use objc2_av_foundation::{
    AVAuthorizationStatus, AVCaptureConnection, AVCaptureDevice, AVCaptureDeviceInput, AVCaptureMetadataOutput,
    AVCaptureMetadataOutputObjectsDelegate, AVCaptureSession, AVCaptureSessionRuntimeErrorNotification,
    AVCaptureSessionWasInterruptedNotification, AVCaptureVideoPreviewLayer, AVLayerVideoGravityResizeAspectFill,
    AVMediaTypeVideo, AVMetadataMachineReadableCodeObject, AVMetadataObject, AVMetadataObjectTypeQRCode,
};
use objc2_foundation::{NSArray, NSNotification, NSNotificationCenter, NSObjectProtocol, NSOperationQueue, NSString};
use objc2_ui_kit::{
    UIBarButtonItem, UIBarButtonSystemItem, UIColor, UIModalPresentationStyle, UINavigationController, UIPasteboard,
    UIView, UIViewController,
};
use raw_window_handle::RawWindowHandle;
use tokio::sync::oneshot;

use super::ScanOutcome;

static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);
static CAPTURE_QUEUE: OnceLock<DispatchRetained<DispatchQueue>> = OnceLock::new();

thread_local! {
    static ACTIVE: RefCell<Option<ScanRequest>> = const { RefCell::new(None) };
}

struct ScanRequest {
    id: u64,
    window: RawHandleWrapper,
    result: oneshot::Sender<ScanOutcome>,
    capture: Option<Capture>,
}

struct Capture {
    navigation: Retained<UINavigationController>,
    session: Retained<AVCaptureSession>,
    observers: [Retained<ProtocolObject<dyn NSObjectProtocol>>; 2],
}

struct RequestGuard(u64);

impl Drop for RequestGuard {
    fn drop(&mut self) {
        cancel(self.0);
    }
}

// Only startRunning/stopRunning run through this handle, both on one serial
// queue shared by all scans. UI objects and configuration stay on the main thread.
struct RunningSession(Retained<AVCaptureSession>);

// SAFETY: AVFoundation supports moving blocking session start/stop off the UI
// thread. The serial queue orders them, including across a scan being replaced.
unsafe impl Send for RunningSession {}

impl RunningSession {
    fn start(self, id: u64) {
        unsafe { self.0.startRunning() };
        if !unsafe { self.0.isRunning() } {
            DispatchQueue::main().exec_async(move || finish(id, ScanOutcome::Unavailable));
        }
    }

    fn stop(self) {
        unsafe { self.0.stopRunning() };
    }
}

struct ScannerView {
    request: u64,
    preview: Retained<AVCaptureVideoPreviewLayer>,
}

define_class!(
    #[unsafe(super(UIViewController))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ScannerView]
    struct PairingCameraController;

    impl PairingCameraController {
        #[unsafe(method(viewDidLayoutSubviews))]
        fn layout_preview(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidLayoutSubviews] };
            if let Some(view) = self.view() {
                let preview = &self.ivars().preview;
                preview.setFrame(view.bounds());
                orient_preview(preview, &view);
            }
        }

        #[unsafe(method(viewDidDisappear:))]
        fn camera_disappeared(&self, animated: bool) {
            let _: () = unsafe { msg_send![super(self), viewDidDisappear: animated] };
            cancel(self.ivars().request);
        }

        #[unsafe(method(cancelPairingScan))]
        fn cancel_scan(&self) {
            cancel(self.ivars().request);
        }
    }

    unsafe impl NSObjectProtocol for PairingCameraController {}

    unsafe impl AVCaptureMetadataOutputObjectsDelegate for PairingCameraController {
        #[unsafe(method(captureOutput:didOutputMetadataObjects:fromConnection:))]
        fn receive_code(
            &self,
            _output: &AVCaptureMetadataOutput,
            entries: &NSArray<AVMetadataObject>,
            _connection: &AVCaptureConnection,
        ) {
            let text = entries.iter().find_map(|entry| {
                let qr = entry.downcast::<AVMetadataMachineReadableCodeObject>().ok()?;
                unsafe { qr.stringValue() }.map(|value| value.to_string())
            });
            if let Some(text) = text {
                let id = self.ivars().request;
                DispatchQueue::main().exec_async(move || finish(id, ScanOutcome::Text(text)));
            }
        }
    }
);

pub(in super::super) async fn scan(window: RawHandleWrapper) -> ScanOutcome {
    let id = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
    let _guard = RequestGuard(id);
    let (result, receipt) = oneshot::channel();
    DispatchQueue::main().exec_async(move || {
        let request = ScanRequest {
            id,
            window,
            result,
            capture: None,
        };
        let busy = ACTIVE.with_borrow_mut(|current| {
            if current.is_some() {
                return true;
            }
            *current = Some(request);
            false
        });
        if !busy {
            authorize(id);
        }
    });
    receipt.await.unwrap_or(ScanOutcome::Unavailable)
}

pub(in super::super) fn copy_to_clipboard(value: &str) -> bool {
    if MainThreadMarker::new().is_none() {
        return false;
    }
    // The global pasteboard is written only from the explicit copy action.
    unsafe { UIPasteboard::generalPasteboard().setString(Some(&NSString::from_str(value))) };
    true
}

fn authorize(id: u64) {
    let Some(media) = (unsafe { AVMediaTypeVideo }) else {
        finish(id, ScanOutcome::Unavailable);
        return;
    };
    match unsafe { AVCaptureDevice::authorizationStatusForMediaType(media) } {
        AVAuthorizationStatus::Authorized => present(id),
        AVAuthorizationStatus::NotDetermined => {
            let completion = RcBlock::new(move |granted: Bool| {
                DispatchQueue::main().exec_async(move || {
                    if granted.as_bool() {
                        present(id);
                    } else {
                        finish(id, ScanOutcome::PermissionDenied);
                    }
                });
            });
            unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(media, &completion) };
        }
        AVAuthorizationStatus::Restricted | AVAuthorizationStatus::Denied => finish(id, ScanOutcome::PermissionDenied),
        _ => finish(id, ScanOutcome::Unavailable),
    }
}

fn present(id: u64) {
    let window = ACTIVE.with_borrow(|current| {
        current
            .as_ref()
            .filter(|scan| scan.id == id)
            .map(|scan| scan.window.clone())
    });
    let Some(window) = window else { return };
    let Some(root) = presenter(&window) else {
        finish(id, ScanOutcome::Unavailable);
        return;
    };
    let Some(capture) = MainThreadMarker::new().and_then(|main| prepare_capture(id, main)) else {
        finish(id, ScanOutcome::Unavailable);
        return;
    };
    let navigation = capture.navigation.clone();
    let session = RunningSession(capture.session.clone());
    ACTIVE.with_borrow_mut(|current| {
        if let Some(request) = current.as_mut() {
            request.capture = Some(capture);
        }
    });
    root.presentViewController_animated_completion(&navigation, true, None);
    capture_queue().exec_async(move || session.start(id));
}

fn presenter(window: &RawHandleWrapper) -> Option<Retained<UIViewController>> {
    let RawWindowHandle::UiKit(handle) = window.get_window_handle() else {
        return None;
    };
    let pointer = handle.ui_view_controller?;
    // SAFETY: The operation runs on the main thread, and RawHandleWrapper
    // holds the window handle for the lifetime of this request.
    let root = unsafe { Retained::retain(pointer.cast::<UIViewController>().as_ptr()) }?;
    root.presentedViewController().is_none().then_some(root)
}

#[allow(
    deprecated,
    reason = "Scene interface orientation and videoOrientation support the iOS 16 baseline"
)]
fn orient_preview(preview: &AVCaptureVideoPreviewLayer, view: &UIView) {
    use objc2_av_foundation::AVCaptureVideoOrientation as Video;
    use objc2_ui_kit::UIInterfaceOrientation as Interface;

    let interface = view
        .window()
        .and_then(|window| window.windowScene())
        .map(|scene| scene.interfaceOrientation());
    let orientation = match interface {
        Some(Interface::PortraitUpsideDown) => Video::PortraitUpsideDown,
        Some(Interface::LandscapeLeft) => Video::LandscapeLeft,
        Some(Interface::LandscapeRight) => Video::LandscapeRight,
        _ => Video::Portrait,
    };
    if let Some(connection) = unsafe { preview.connection() }
        && unsafe { connection.isVideoOrientationSupported() }
    {
        unsafe { connection.setVideoOrientation(orientation) };
    }
}

fn prepare_capture(id: u64, main: MainThreadMarker) -> Option<Capture> {
    let media = unsafe { AVMediaTypeVideo }?;
    let device = unsafe { AVCaptureDevice::defaultDeviceWithMediaType(media) }?;
    let input = unsafe { AVCaptureDeviceInput::deviceInputWithDevice_error(&device) }.ok()?;
    let session = unsafe { AVCaptureSession::new() };
    let output = unsafe { AVCaptureMetadataOutput::new() };
    if !unsafe { session.canAddInput(&input) } {
        return None;
    }
    unsafe { session.addInput(&input) };
    if !unsafe { session.canAddOutput(&output) } {
        return None;
    }
    unsafe { session.addOutput(&output) };
    let qr = unsafe { AVMetadataObjectTypeQRCode };
    if !unsafe { output.availableMetadataObjectTypes() }
        .iter()
        .any(|kind| &*kind == qr)
    {
        return None;
    }

    let preview = unsafe { AVCaptureVideoPreviewLayer::layerWithSession(&session) };
    if let Some(gravity) = unsafe { AVLayerVideoGravityResizeAspectFill } {
        unsafe { preview.setVideoGravity(gravity) };
    }
    let allocated = PairingCameraController::alloc(main).set_ivars(ScannerView { request: id, preview });
    let controller: Retained<PairingCameraController> = unsafe { msg_send![super(allocated), init] };
    let view = controller.view()?;
    view.setBackgroundColor(Some(&UIColor::blackColor()));
    view.layer().addSublayer(&controller.ivars().preview);
    let cancel = unsafe {
        UIBarButtonItem::initWithBarButtonSystemItem_target_action(
            UIBarButtonItem::alloc(main),
            UIBarButtonSystemItem::Cancel,
            Some(&controller),
            Some(sel!(cancelPairingScan)),
        )
    };
    controller.navigationItem().setLeftBarButtonItem(Some(&cancel));
    let navigation =
        UINavigationController::initWithRootViewController(UINavigationController::alloc(main), &controller);
    navigation.setModalPresentationStyle(UIModalPresentationStyle::FullScreen);

    // Keep the delegate and its preview owned by the navigation controller.
    unsafe {
        output.setMetadataObjectsDelegate_queue(
            Some(ProtocolObject::from_ref(&*controller)),
            Some(DispatchQueue::main()),
        );
        output.setMetadataObjectTypes(Some(&NSArray::from_slice(&[qr])));
    }
    let observer = RcBlock::new(move |_event: NonNull<NSNotification>| {
        DispatchQueue::main().exec_async(move || finish(id, ScanOutcome::Unavailable));
    });
    let center = NSNotificationCenter::defaultCenter();
    let main_queue = NSOperationQueue::mainQueue();
    let source: &AnyObject = &session;
    let observers = unsafe {
        [
            AVCaptureSessionRuntimeErrorNotification,
            AVCaptureSessionWasInterruptedNotification,
        ]
    }
    .map(|name| unsafe {
        center.addObserverForName_object_queue_usingBlock(Some(name), Some(source), Some(&main_queue), &observer)
    });
    Some(Capture {
        navigation,
        session,
        observers,
    })
}

fn finish(id: u64, outcome: ScanOutcome) {
    let current = ACTIVE.with_borrow_mut(|current| {
        if current.as_ref().is_some_and(|scan| scan.id == id) {
            current.take()
        } else {
            None
        }
    });
    let Some(request) = current else { return };
    if let Some(capture) = request.capture {
        let center = NSNotificationCenter::defaultCenter();
        for observer in &capture.observers {
            let observer: &ProtocolObject<dyn NSObjectProtocol> = observer;
            unsafe { center.removeObserver(observer.as_ref()) };
        }
        let session = RunningSession(capture.session);
        capture_queue().exec_async(move || session.stop());
        capture.navigation.dismissViewControllerAnimated_completion(true, None);
    }
    let _ = request.result.send(outcome);
}

fn cancel(id: u64) {
    DispatchQueue::main().exec_async(move || finish(id, ScanOutcome::Cancelled));
}

fn capture_queue() -> &'static DispatchQueue {
    CAPTURE_QUEUE.get_or_init(|| DispatchQueue::new("fun.eztools.lianyin.pairing-camera", DispatchQueueAttr::SERIAL))
}
