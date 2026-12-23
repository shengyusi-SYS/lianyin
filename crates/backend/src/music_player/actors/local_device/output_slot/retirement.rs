use super::*;

impl OutputRouteOwner {
    /// Complete the old media lease only after the successor owns an active slot
    /// on the same physical route. The existing stream moves with that slot.
    pub(crate) fn transfer_retired_media(
        &mut self,
        retired: &RendererBinding,
        replacement: &RendererBinding,
        proof: TerminalAck,
    ) -> Result<(), OutputRouteError> {
        self.validate_binding(retired)?;
        self.validate_binding(replacement)?;
        if !self.is_available()
            || !self.binding_is_active(replacement)
            || self.policy_snapshot().headphones_disconnected
        {
            return Err(OutputRouteError::LeaseUnavailable);
        }
        let (Some(previous_scope), Some(next_scope)) = (retired.output_scope(), replacement.output_scope()) else {
            return Err(OutputRouteError::IdentityMismatch);
        };
        if !next_scope.is_seek_successor_of(previous_scope) {
            return Err(OutputRouteError::IdentityMismatch);
        }
        if !proof.media_retired() || proof.stream_released() || proof.callback_stopped() {
            return Err(OutputRouteError::TerminalNotAcknowledged);
        }
        let record = self.bindings.get_mut(&retired.lease_id()).expect("validated binding");
        if record.phase != BindingPhase::Invalidated {
            return Err(OutputRouteError::NotInvalidated);
        }
        record.phase = BindingPhase::FinalAcknowledged;
        self.release(retired)?;
        Ok(())
    }
}
