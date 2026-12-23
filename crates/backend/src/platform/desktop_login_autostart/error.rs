use lianyin_share::structs::invoke::{DesktopLoginAutostartActualState, DesktopLoginAutostartUnknownReason};

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum DesktopLoginAutostartError {
    #[error("desktop login autostart verification mismatch: desired={desired}, actual={actual:?}")]
    VerificationMismatch {
        desired: bool,
        actual: DesktopLoginAutostartActualState,
    },
    #[error("desktop login autostart cannot be modified: {reason:?}")]
    UnsupportedModification { reason: DesktopLoginAutostartUnknownReason },
}
