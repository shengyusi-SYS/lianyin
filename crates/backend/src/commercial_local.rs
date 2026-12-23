//! The local player has no account store, device credentials or activation service.
pub mod manager {
    use lianyin_share::structs::commercial_authorization::{
        CommercialAccessView, CommercialAuthorizationView, CommercialPrimaryAction, CommercialSessionView,
        CommercialTierView,
    };

    pub struct CommercialAuthorizationManager;

    impl CommercialAuthorizationManager {
        pub fn display_projection(&self) -> CommercialAuthorizationView {
            CommercialAuthorizationView {
                session: CommercialSessionView::SignedOut,
                access: CommercialAccessView::LocalOnly,
                tier: CommercialTierView::None,
                trial_expires_at: None,
                current_device_enabled: false,
                device_quota: None,
                online_required_for_account_actions: true,
                has_local_account_scope: false,
                primary_action: CommercialPrimaryAction::None,
            }
        }
    }
}
