//! Winit starts UIApplicationMain without a delegate. The main nib connects
//! only this document callback and leaves window creation to Winit.
use std::sync::LazyLock;

use dispatch2::{DispatchQueue, DispatchRetained};
use lianyin_share::frontend_wake::ForegroundActivation;
use objc2::{ClassType, MainThreadOnly, Message, define_class, rc::autoreleasepool, runtime::AnyObject};
use objc2_foundation::{NSDictionary, NSObject, NSObjectProtocol, NSString, NSURL};
use objc2_ui_kit::{UIApplication, UIApplicationDelegate};

use crate::plugin::ios_files;

// A provider may need to download the file. Preserve delivery order without
// holding the main thread or keeping a Rust worker running between requests.
static COPIES: LazyLock<DispatchRetained<DispatchQueue>> =
    LazyLock::new(|| DispatchQueue::new("fun.eztools.lianyin.open-files", None));

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "LianyinDocumentDelegate"]
    struct LianyinDocumentDelegate;

    unsafe impl NSObjectProtocol for LianyinDocumentDelegate {}

    unsafe impl UIApplicationDelegate for LianyinDocumentDelegate {
        #[unsafe(method(application:openURL:options:))]
        unsafe fn application_open_url_options(
            &self,
            _application: &UIApplication,
            url: &NSURL,
            _options: &NSDictionary<NSString, AnyObject>,
        ) -> bool {
            let accepted = url.isFileURL();
            if accepted {
                let document = url.retain();
                COPIES.exec_async(move || {
                    autoreleasepool(|_| {
                        let file = ios_files::open_document(&document);
                        super::deliver(ForegroundActivation {
                            skipped_files: usize::from(file.is_err()),
                            files: file.into_iter().collect(),
                        });
                    })
                });
            }
            accepted
        }
    }
);

pub(super) fn install() {
    // Register the Rust-defined class before UIKit decodes AudioOpen.nib.
    let _ = LianyinDocumentDelegate::class();
}
