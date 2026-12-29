use crate::{
    AdministratorBrowserStart, AppendConfigurationRestoreVerification, IssuedShareGrant,
    VerifyAdministratorBearer,
};
use std::fmt;

impl fmt::Debug for IssuedShareGrant {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IssuedShareGrant")
            .field(
                "grant_id",
                &self.grant.as_ref().map(|grant| grant.grant_id.as_str()),
            )
            .field("url", &"[redacted]")
            .finish()
    }
}

impl fmt::Debug for VerifyAdministratorBearer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("VerifyAdministratorBearer")
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for AdministratorBrowserStart {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AdministratorBrowserStart")
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for AppendConfigurationRestoreVerification {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AppendConfigurationRestoreVerification")
            .field("preparation_id", &self.preparation_id)
            .field("offset", &self.offset)
            .field("data", &"[redacted]")
            .finish()
    }
}
