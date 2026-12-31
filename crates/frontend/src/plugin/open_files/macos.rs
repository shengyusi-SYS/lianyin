//! Winit owns NSApplication's delegate. Register only the Finder open-documents
//! event during launch, leaving focus, termination and reopen to AppKit/Winit.
use std::path::PathBuf;

use lianyin_share::frontend_wake::ForegroundActivation;
use objc2::{ClassType, MainThreadOnly, define_class, sel};
use objc2_app_kit::NSApplicationWillFinishLaunchingNotification;
use objc2_foundation::{
    NSAppleEventDescriptor as Descriptor, NSAppleEventManager, NSNotification, NSNotificationCenter, NSObject,
    NSObjectProtocol,
};

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    struct LianyinOpenDocuments;

    unsafe impl NSObjectProtocol for LianyinOpenDocuments {}

    impl LianyinOpenDocuments {
        #[unsafe(method(onWillFinishLaunching:))]
        fn will_finish(_notification: &NSNotification) {
            // The class itself lives for the entire process. The selector takes
            // the two descriptors expected by NSAppleEventManager.
            unsafe {
                NSAppleEventManager::sharedAppleEventManager().setEventHandler_andSelector_forEventClass_andEventID(
                    Self::class().as_ref(),
                    sel!(handleOpenDocuments:withReplyEvent:),
                    u32::from_be_bytes(*b"aevt"),
                    u32::from_be_bytes(*b"odoc"),
                );
            }
        }

        #[unsafe(method(handleOpenDocuments:withReplyEvent:))]
        fn open(event: &Descriptor, _reply: Option<&Descriptor>) {
            let mut request = ForegroundActivation::default();
            if let Some(items) = event.paramDescriptorForKeyword(u32::from_be_bytes(*b"----")) {
                // Apple Event descriptor lists are one-based.
                for index in 1..=items.numberOfItems() {
                    let path = items.descriptorAtIndex(index)
                        .and_then(|item| item.coerceToDescriptorType(u32::from_be_bytes(*b"furl")))
                        .and_then(|item| item.fileURLValue())
                        .filter(|url| url.isFileURL())
                        .and_then(|url| url.path());
                    match path {
                        Some(path) => request.files.push(PathBuf::from(path.to_string())),
                        None => request.skipped_files += 1,
                    }
                }
            }
            if request.is_window_only() { request.skipped_files = 1; }
            super::deliver(request);
        }
    }
);

pub(super) fn install() {
    // This is installed before Winit starts NSApplication's event loop.
    unsafe {
        NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
            LianyinOpenDocuments::class().as_ref(),
            sel!(onWillFinishLaunching:),
            Some(NSApplicationWillFinishLaunchingNotification),
            None,
        );
    }
}
