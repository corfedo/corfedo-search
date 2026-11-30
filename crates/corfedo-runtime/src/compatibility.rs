//! Registration acceptance must agree with capabilities implemented by this binary.
use corfedo_protocol::engine as p;

pub const ENGINE_RELEASE: &str = env!("CARGO_PKG_VERSION");
pub fn artifact_formats() -> Vec<u32> {
    vec![corfedo_shard::FORMAT_VERSION]
}

#[derive(Debug, thiserror::Error)]
pub enum RegistrationError {
    #[error("registration rejected: {0:?}")]
    Rejected(p::RegistrationRejectionReason),
    #[error("registration was not accepted ({0})")]
    NotAccepted(i32),
    #[error("invalid registration response: {0}")]
    Invalid(&'static str),
}

pub fn validate_acceptance(
    ack: &p::RegisterNodeResponse,
    role: p::NodeRole,
) -> Result<(), RegistrationError> {
    if ack.decision == p::LifecycleDecision::Rejected as i32 {
        let reason = p::RegistrationRejectionReason::try_from(ack.rejection_reason)
            .ok()
            .filter(|r| *r != p::RegistrationRejectionReason::Unspecified)
            .ok_or(RegistrationError::Invalid("rejection reason"))?;
        if ack.selection.is_some() {
            return Err(RegistrationError::Invalid("rejected selection"));
        }
        return Err(RegistrationError::Rejected(reason));
    }
    if ack.decision != p::LifecycleDecision::Accepted as i32 {
        return Err(RegistrationError::NotAccepted(ack.decision));
    }
    if ack.rejection_reason != p::RegistrationRejectionReason::Unspecified as i32 {
        return Err(RegistrationError::Invalid("accepted rejection reason"));
    }
    let selection = ack
        .selection
        .as_ref()
        .ok_or(RegistrationError::Invalid("missing selection"))?;
    let versions = match role {
        p::NodeRole::Indexer => corfedo_protocol::INDEXER_PROTOCOL_VERSIONS,
        p::NodeRole::Search => corfedo_protocol::SEARCH_PROTOCOL_VERSIONS,
        _ => return Err(RegistrationError::Invalid("unsupported role")),
    };
    if !versions.contains(&selection.protocol_version) {
        return Err(RegistrationError::Invalid("unsupported selected protocol"));
    }
    if !artifact_formats().contains(&selection.artifact_format) {
        return Err(RegistrationError::Invalid(
            "unsupported selected artifact format",
        ));
    }
    Ok(())
}
