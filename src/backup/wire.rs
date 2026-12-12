//! JSON wire models for KeepPeek configuration bundles and staged restores.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

mod proto_u64 {
    use super::*;
    use serde::de;

    pub(super) fn serialize<S: Serializer>(value: &u64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&value.to_string())
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
        struct Visitor;
        impl de::Visitor<'_> for Visitor {
            type Value = u64;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("an unsigned 64-bit integer or decimal string")
            }

            fn visit_u64<E: de::Error>(self, value: u64) -> Result<u64, E> {
                Ok(value)
            }

            fn visit_i64<E: de::Error>(self, value: i64) -> Result<u64, E> {
                u64::try_from(value).map_err(|_| de::Error::custom("negative integer for uint64"))
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<u64, E> {
                value
                    .parse::<u64>()
                    .map_err(|_| de::Error::custom("invalid decimal uint64 string"))
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

mod proto_opt_u64 {
    use super::*;

    pub(super) fn serialize<S: Serializer>(
        value: &Option<u64>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(value) => serializer.serialize_str(&value.to_string()),
            None => serializer.serialize_none(),
        }
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<u64>, D::Error> {
        #[derive(Deserialize)]
        struct Wrapper(#[serde(with = "proto_u64")] u64);
        Option::<Wrapper>::deserialize(deserializer).map(|opt| opt.map(|wrapper| wrapper.0))
    }
}

macro_rules! wire_enum {
    (
        $(#[$meta:meta])*
        $vis:vis enum $name:ident {
            $($(#[$vmeta:meta])* $variant:ident = $num:expr => $wire:literal),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
        #[repr(i32)]
        $vis enum $name {
            $(
                $(#[$vmeta])*
                $variant = $num,
            )+
        }

        impl $name {
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $wire,)+
                }
            }
        }

        impl TryFrom<i32> for $name {
            type Error = ();

            fn try_from(value: i32) -> Result<Self, Self::Error> {
                match value {
                    $($num => Ok(Self::$variant),)+
                    _ => Err(()),
                }
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct Visitor;
                impl serde::de::Visitor<'_> for Visitor {
                    type Value = $name;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        formatter.write_str("a valid enum string or integer discriminant")
                    }

                    fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                        match value {
                            $($wire => Ok($name::$variant),)+
                            _ => Err(serde::de::Error::custom(format!("unknown variant `{value}`"))),
                        }
                    }

                    fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Self::Value, E> {
                        let code = i32::try_from(value)
                            .map_err(|_| serde::de::Error::custom("enum value out of range"))?;
                        $name::try_from(code)
                            .map_err(|()| serde::de::Error::custom(format!("unknown enum code {code}")))
                    }

                    fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Self::Value, E> {
                        let code = i32::try_from(value)
                            .map_err(|_| serde::de::Error::custom("enum value out of range"))?;
                        $name::try_from(code)
                            .map_err(|()| serde::de::Error::custom(format!("unknown enum code {code}")))
                    }
                }
                deserializer.deserialize_any(Visitor)
            }
        }
    };
}

wire_enum! {
    pub enum BackupSection {
        #[default]
        Unspecified = 0 => "BACKUP_SECTION_UNSPECIFIED",
        RuntimeConfig = 1 => "BACKUP_SECTION_RUNTIME_CONFIG",
        CameraDatabase = 2 => "BACKUP_SECTION_CAMERA_DATABASE",
        RecordingCatalog = 3 => "BACKUP_SECTION_RECORDING_CATALOG",
        EventMetadata = 4 => "BACKUP_SECTION_EVENT_METADATA",
        EventThumbnails = 5 => "BACKUP_SECTION_EVENT_THUMBNAILS",
        Groups = 6 => "BACKUP_SECTION_GROUPS",
        Layouts = 7 => "BACKUP_SECTION_LAYOUTS",
        Notifications = 8 => "BACKUP_SECTION_NOTIFICATIONS",
        Integrations = 9 => "BACKUP_SECTION_INTEGRATIONS",
        Access = 10 => "BACKUP_SECTION_ACCESS",
        StateStore = 11 => "BACKUP_SECTION_STATE_STORE",
        ConfigurationTemplates = 12 => "BACKUP_SECTION_CONFIGURATION_TEMPLATES",
    }
}

wire_enum! {
    pub enum BackupSecretPolicy {
        #[default]
        Unspecified = 0 => "BACKUP_SECRET_POLICY_UNSPECIFIED",
        ReferencesOnly = 1 => "BACKUP_SECRET_POLICY_REFERENCES_ONLY",
    }
}

wire_enum! {
    pub enum RestoreState {
        #[default]
        Unspecified = 0 => "RESTORE_STATE_UNSPECIFIED",
        Staging = 1 => "RESTORE_STATE_STAGING",
        AwaitingRestart = 2 => "RESTORE_STATE_AWAITING_RESTART",
        Verifying = 3 => "RESTORE_STATE_VERIFYING",
        Complete = 4 => "RESTORE_STATE_COMPLETE",
        RollingBack = 5 => "RESTORE_STATE_ROLLING_BACK",
        RolledBack = 6 => "RESTORE_STATE_ROLLED_BACK",
        Failed = 7 => "RESTORE_STATE_FAILED",
    }
}

wire_enum! {
    pub enum RestoreIssueSeverity {
        #[default]
        Unspecified = 0 => "RESTORE_ISSUE_SEVERITY_UNSPECIFIED",
        Information = 1 => "RESTORE_ISSUE_SEVERITY_INFORMATION",
        Warning = 2 => "RESTORE_ISSUE_SEVERITY_WARNING",
        Blocking = 3 => "RESTORE_ISSUE_SEVERITY_BLOCKING",
    }
}

wire_enum! {
    pub enum BackupPathKind {
        #[default]
        Unspecified = 0 => "BACKUP_PATH_KIND_UNSPECIFIED",
        ConfigDirectory = 1 => "BACKUP_PATH_KIND_CONFIG_DIRECTORY",
        RecordingCatalog = 2 => "BACKUP_PATH_KIND_RECORDING_CATALOG",
        LongTermMedia = 3 => "BACKUP_PATH_KIND_LONG_TERM_MEDIA",
        EventThumbnails = 4 => "BACKUP_PATH_KIND_EVENT_THUMBNAILS",
        NotificationDatabase = 5 => "BACKUP_PATH_KIND_NOTIFICATION_DATABASE",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct BackupSource {
    pub operating_system: String,
    pub architecture: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct BackupPath {
    pub kind: BackupPathKind,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct BackupSectionDescriptor {
    pub section: BackupSection,
    pub path: String,
    pub schema_version: u32,
    #[serde(with = "proto_u64")]
    pub bytes: u64,
    pub sha256: String,
    pub revision: String,
    pub dependencies: Vec<BackupSection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct BackupManifest {
    pub format_version: u32,
    #[serde(with = "proto_u64")]
    pub created_at_unix_ms: u64,
    pub keeppeek_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<BackupSource>,
    pub feature_capabilities: Vec<String>,
    pub secret_policy: BackupSecretPolicy,
    pub sections: Vec<BackupSectionDescriptor>,
    pub omitted_data: Vec<String>,
    pub required_secret_references: Vec<String>,
    pub source_paths: Vec<BackupPath>,
    pub snapshot_revision: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct RestorePathMapping {
    pub kind: BackupPathKind,
    pub source_path: String,
    pub target_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct CreateRestorePlanRequest {
    pub client_request_id: String,
    pub backup_id: String,
    pub sections: Vec<BackupSection>,
    pub path_mappings: Vec<RestorePathMapping>,
    pub expected_target_revision: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct BackupMigration {
    pub section: BackupSection,
    pub source_schema_version: u32,
    pub target_schema_version: u32,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct RestoreIssue {
    pub severity: RestoreIssueSeverity,
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub section: Option<BackupSection>,
    pub field: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct RestoreCapacityCheck {
    pub kind: BackupPathKind,
    pub target_path: String,
    #[serde(with = "proto_u64")]
    pub required_bytes: u64,
    #[serde(with = "proto_u64")]
    pub available_bytes: u64,
    pub writable: bool,
    pub sufficient: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct RestoreRestartImpact {
    pub server_restart_required: bool,
    pub components: Vec<String>,
    pub consequence: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct RestorePlan {
    pub plan_id: String,
    pub backup_id: String,
    pub archive_sha256: String,
    #[serde(with = "proto_u64")]
    pub created_at_unix_ms: u64,
    #[serde(with = "proto_u64")]
    pub expires_at_unix_ms: u64,
    pub target_revision: String,
    pub selected_sections: Vec<BackupSection>,
    pub path_mappings: Vec<RestorePathMapping>,
    pub migrations: Vec<BackupMigration>,
    pub issues: Vec<RestoreIssue>,
    pub capacity_checks: Vec<RestoreCapacityCheck>,
    pub required_secret_references: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restart_impact: Option<RestoreRestartImpact>,
    pub can_activate: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct RestoreHealthCheck {
    pub name: String,
    pub passed: bool,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct BackupProgress {
    pub completed_per_mille: u32,
    #[serde(with = "proto_u64")]
    pub completed_bytes: u64,
    #[serde(with = "proto_opt_u64", skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_section: Option<BackupSection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct RestoreRecord {
    pub restore_id: String,
    pub plan_id: String,
    pub backup_id: String,
    pub state: RestoreState,
    #[serde(with = "proto_u64")]
    pub created_at_unix_ms: u64,
    #[serde(with = "proto_u64")]
    pub updated_at_unix_ms: u64,
    #[serde(with = "proto_opt_u64", skip_serializing_if = "Option::is_none")]
    pub rollback_expires_at_unix_ms: Option<u64>,
    pub target_revision: String,
    pub restart_required: bool,
    pub health_checks: Vec<RestoreHealthCheck>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<BackupProgress>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<crate::api::Status>,
}
