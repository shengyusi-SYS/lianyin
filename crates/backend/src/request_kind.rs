/// Request intent selects target admission; request results never own connection state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RequestKind {
    UserDirectedRead,
    UserDirectedManage,
    Pairing,
    OnlineOnlyBroadcast,
    BackgroundSync,
    StreamTransfer,
}
