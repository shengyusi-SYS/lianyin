#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BackTargetKind {
    None,
    Blocker,
    DesignOverlay,
    PrivatePopup,
    DialogOverlay,
    NavigationBusy,
    PagePrivate,
    History,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BackTargetFamily {
    None,
    RemoteLibraryAllSubtree,
    SetupHost,
    DesignOverlay,
    CreateMusiclistDialog,
    ImportMusiclistDialog,
    SavePlaylistAsMusiclistDialog,
    DialogOverlay,
    LibraryDetailPage,
    PlayerPage,
    PageParent,
    RouterHistory,
    RouterPending,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BackTarget {
    pub kind: BackTargetKind,
    pub family: BackTargetFamily,
}

impl BackTarget {
    pub(crate) const NONE: Self = Self {
        kind: BackTargetKind::None,
        family: BackTargetFamily::None,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BackOutcome {
    BlockConsumed,
    PrivateOverlayDismissed,
    DialogClosed,
    DialogBackConsumed,
    NavigationBusy,
    PagePrivateBack,
    RouterBack,
    StaleIgnored,
    Unhandled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrivateBackReadiness {
    Absent,
    Dismiss,
    Block,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ResolveBackTargetInput {
    pub remote_library_all_subtree: Option<BackTarget>,
    pub private_blocker: Option<BackTarget>,
    pub design_overlay: Option<BackTarget>,
    pub private_popup: Option<BackTarget>,
    pub dialog_overlay: Option<BackTarget>,
    pub setup_host: bool,
    pub router_pending: bool,
    pub page_private: Option<BackTarget>,
    pub history: Option<BackTarget>,
}

pub(crate) fn resolve_current_back_target(input: ResolveBackTargetInput) -> BackTarget {
    if let Some(target) = input
        .remote_library_all_subtree
        .or(input.private_blocker)
        .or(input.design_overlay)
        .or(input.private_popup)
        .or(input.dialog_overlay)
    {
        return target;
    }
    if input.setup_host {
        return BackTarget {
            kind: BackTargetKind::Blocker,
            family: BackTargetFamily::SetupHost,
        };
    }
    if input.router_pending {
        return BackTarget {
            kind: BackTargetKind::NavigationBusy,
            family: BackTargetFamily::RouterPending,
        };
    }
    input.page_private.or(input.history).unwrap_or(BackTarget::NONE)
}

impl BackTarget {
    pub(crate) fn from_private(family: BackTargetFamily, readiness: PrivateBackReadiness) -> Option<Self> {
        let kind = match readiness {
            PrivateBackReadiness::Absent => return None,
            PrivateBackReadiness::Dismiss => BackTargetKind::PrivatePopup,
            PrivateBackReadiness::Block => BackTargetKind::Blocker,
        };
        Some(Self { kind, family })
    }
}
