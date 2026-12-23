use anyhow::Result;
use lianyin_share::structs::invoke::{GetLocalIdentityReturn, UpdateDisplayNameInvoke, UpdateDisplayNameReturn};

use super::Handler;
use super::identity_sync::LocalIdentityUpdateSource;

impl Handler {
    /// 获取本机身份信息（不含私钥）
    pub async fn get_local_identity(&self) -> Result<GetLocalIdentityReturn> {
        let identity = self.db.get_auth_identity()?;
        Ok(identity.to_public_info())
    }

    /// 更新本机显示名称，并向 Bound/Authorized 对端广播变更
    #[tracing::instrument(skip_all)]
    pub async fn update_display_name(&self, params: UpdateDisplayNameInvoke) -> Result<UpdateDisplayNameReturn> {
        let display_name = lianyin_share::user_text::normalize_required_name(&params.display_name)?;
        self.apply_local_identity_display_name(LocalIdentityUpdateSource::UserRename, display_name)
            .await
    }
}
