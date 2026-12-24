//! Bundled KeepPeek MCP agent skill rendering and file export.
//!
//! Operators can list, inspect, or export bundled `SKILL.md` documents with
//! `keeppeek mcp skill [--list] [<SKILL>] [--output <DIR>]`.

use std::path::{Path, PathBuf};

/// File name written by `keeppeek mcp skill --output <DIR>`.
pub const SKILL_FILE_NAME: &str = "SKILL.md";
/// License file written next to `SKILL.md` by `keeppeek mcp skill --output <DIR>`.
pub const LICENSE_FILE_NAME: &str = "LICENSE";

const KEEPPEEK_MCP_MARKDOWN: &str = include_str!("../../.agents/skills/keeppeek-mcp/SKILL.md");
const KEEPPEEK_MCP_LICENSE: &str = include_str!("../../.agents/skills/keeppeek-mcp/LICENSE");
const KEEPPEEK_CAMERA_DEBUG_MARKDOWN: &str =
    include_str!("../../.agents/skills/keeppeek-camera-debug/SKILL.md");
const KEEPPEEK_CAMERA_DEBUG_LICENSE: &str =
    include_str!("../../.agents/skills/keeppeek-camera-debug/LICENSE");
const KEEPPEEK_CAMERA_SHARE_MARKDOWN: &str =
    include_str!("../../.agents/skills/keeppeek-camera-share/SKILL.md");
const KEEPPEEK_CAMERA_SHARE_LICENSE: &str =
    include_str!("../../.agents/skills/keeppeek-camera-share/LICENSE");

/// Identifier for a bundled KeepPeek agent skill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BundledSkill {
    /// Primary KeepPeek setup, onboarding, configuration, and health skill.
    KeeppeekMcp,
    /// Camera protocol debugging, PCAPNG capture, and offline replay skill.
    KeeppeekCameraDebug,
    /// Sanitized camera compatibility report export and Hardware Discussion publishing skill.
    KeeppeekCameraShare,
}

const ALL_SKILLS: [BundledSkill; 3] = [
    BundledSkill::KeeppeekMcp,
    BundledSkill::KeeppeekCameraDebug,
    BundledSkill::KeeppeekCameraShare,
];

impl BundledSkill {
    /// Returns the canonical skill name used in frontmatter and directories.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::KeeppeekMcp => "keeppeek-mcp",
            Self::KeeppeekCameraDebug => "keeppeek-camera-debug",
            Self::KeeppeekCameraShare => "keeppeek-camera-share",
        }
    }

    /// Returns a concise one-line description of the bundled skill.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::KeeppeekMcp => {
                "Set up KeepPeek MCP, onboard cameras without plaintext secrets, and inspect health or logs."
            }
            Self::KeeppeekCameraDebug => {
                "Capture decrypted camera traffic and bitstreams via MCP and reproduce fixes offline with ReplayCameraServer."
            }
            Self::KeeppeekCameraShare => {
                "Export sanitized camera configs via MCP and publish Hardware compatibility discussions to GitHub."
            }
        }
    }
}

/// Returns every bundled KeepPeek agent skill in display order.
#[must_use]
pub const fn list_skills() -> &'static [BundledSkill] {
    &ALL_SKILLS
}

/// Resolves a skill name or supported alias into a [`BundledSkill`].
///
/// # Errors
///
/// Returns an error when `name` is empty or does not match a bundled skill.
pub fn resolve_skill(name: &str) -> anyhow::Result<BundledSkill> {
    let normalized = name.trim();
    match normalized {
        "keeppeek-mcp" => Ok(BundledSkill::KeeppeekMcp),
        "keeppeek-camera-debug" | "camera-debug" => Ok(BundledSkill::KeeppeekCameraDebug),
        "keeppeek-camera-share" | "camera-share" => Ok(BundledSkill::KeeppeekCameraShare),
        "" => anyhow::bail!(
            "bundled skill name cannot be empty; run `keeppeek mcp skill --list` to inspect available skills"
        ),
        unknown => anyhow::bail!(
            "unknown bundled skill `{unknown}`; run `keeppeek mcp skill --list` to inspect available skills"
        ),
    }
}

/// Returns the canonical markdown document for the requested [`BundledSkill`].
#[must_use]
pub const fn render_named_skill_markdown(skill: BundledSkill) -> &'static str {
    match skill {
        BundledSkill::KeeppeekMcp => KEEPPEEK_MCP_MARKDOWN,
        BundledSkill::KeeppeekCameraDebug => KEEPPEEK_CAMERA_DEBUG_MARKDOWN,
        BundledSkill::KeeppeekCameraShare => KEEPPEEK_CAMERA_SHARE_MARKDOWN,
    }
}

/// Returns the canonical MIT license text for the requested [`BundledSkill`].
#[must_use]
pub const fn render_named_skill_license(skill: BundledSkill) -> &'static str {
    match skill {
        BundledSkill::KeeppeekMcp => KEEPPEEK_MCP_LICENSE,
        BundledSkill::KeeppeekCameraDebug => KEEPPEEK_CAMERA_DEBUG_LICENSE,
        BundledSkill::KeeppeekCameraShare => KEEPPEEK_CAMERA_SHARE_LICENSE,
    }
}

/// Writes `SKILL.md` and `LICENSE` for `skill` into `output_dir` and returns the `SKILL.md` path.
///
/// # Errors
/// Returns an error when creating the directory or writing either file fails.
pub fn write_named_skill_to_dir(skill: BundledSkill, output_dir: &Path) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(output_dir)?;
    let destination = output_dir.join(SKILL_FILE_NAME);
    std::fs::write(&destination, render_named_skill_markdown(skill).as_bytes())?;
    std::fs::write(
        output_dir.join(LICENSE_FILE_NAME),
        render_named_skill_license(skill).as_bytes(),
    )?;
    Ok(destination)
}

/// Returns the bundled `keeppeek-mcp` skill document.
#[must_use]
pub const fn render_skill_markdown() -> &'static str {
    render_named_skill_markdown(BundledSkill::KeeppeekMcp)
}

/// Writes `SKILL.md` for `keeppeek-mcp` into `output_dir`, creating parent directories as needed.
///
/// # Errors
/// Returns an error when creating the directory or writing the file fails.
pub fn write_skill_to_dir(output_dir: &Path) -> anyhow::Result<PathBuf> {
    write_named_skill_to_dir(BundledSkill::KeeppeekMcp, output_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_and_writes_canonical_mcp_skill_markdown() {
        let markdown = render_skill_markdown();
        assert!(markdown.starts_with("---\nname: keeppeek-mcp\n"));
        assert!(markdown.contains("plan_configuration_change"));
        assert!(markdown.contains("get_camera_snapshot"));
        assert_eq!(
            markdown,
            render_named_skill_markdown(BundledSkill::KeeppeekMcp)
        );

        let canonical_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(".agents")
            .join("skills")
            .join("keeppeek-mcp")
            .join(SKILL_FILE_NAME);
        let canonical = std::fs::read_to_string(&canonical_path).unwrap();
        assert_eq!(markdown, canonical);

        let temp_dir =
            std::env::temp_dir().join(format!("keeppeek-mcp-skill-test-{}", uuid::Uuid::new_v4()));
        let path = write_skill_to_dir(&temp_dir).unwrap();
        assert_eq!(path, temp_dir.join(SKILL_FILE_NAME));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), markdown);
        let canonical_license =
            std::fs::read_to_string(canonical_path.parent().unwrap().join(LICENSE_FILE_NAME))
                .unwrap();
        assert_eq!(
            std::fs::read_to_string(temp_dir.join(LICENSE_FILE_NAME)).unwrap(),
            canonical_license
        );
        assert!(canonical_license.starts_with("MIT License\n"));
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn resolves_lists_and_writes_camera_debug_skill_markdown() {
        let skills = list_skills();
        assert_eq!(
            skills,
            &[
                BundledSkill::KeeppeekMcp,
                BundledSkill::KeeppeekCameraDebug,
                BundledSkill::KeeppeekCameraShare,
            ]
        );
        for skill in skills {
            assert!(!skill.name().is_empty());
            assert!(!skill.description().contains('\n'));
        }

        assert_eq!(
            resolve_skill("keeppeek-mcp").unwrap(),
            BundledSkill::KeeppeekMcp
        );
        assert_eq!(
            resolve_skill("keeppeek-camera-debug").unwrap(),
            BundledSkill::KeeppeekCameraDebug
        );
        assert_eq!(
            resolve_skill(" camera-debug ").unwrap(),
            BundledSkill::KeeppeekCameraDebug
        );
        assert_eq!(
            resolve_skill("keeppeek-camera-share").unwrap(),
            BundledSkill::KeeppeekCameraShare
        );
        assert_eq!(
            resolve_skill(" camera-share ").unwrap(),
            BundledSkill::KeeppeekCameraShare
        );
        assert!(resolve_skill("").is_err());
        assert!(resolve_skill("unknown-skill").is_err());

        let markdown = render_named_skill_markdown(BundledSkill::KeeppeekCameraDebug);
        assert!(markdown.starts_with("---\nname: keeppeek-camera-debug\n"));
        assert!(markdown.contains("allow_camera_debugging"));
        assert!(markdown.contains("ReplayCameraServer"));

        let canonical_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(".agents")
            .join("skills")
            .join("keeppeek-camera-debug")
            .join(SKILL_FILE_NAME);
        let canonical = std::fs::read_to_string(&canonical_path).unwrap();
        assert_eq!(markdown, canonical);

        let temp_dir = std::env::temp_dir().join(format!(
            "keeppeek-camera-debug-skill-test-{}",
            uuid::Uuid::new_v4()
        ));
        let path = write_named_skill_to_dir(BundledSkill::KeeppeekCameraDebug, &temp_dir).unwrap();
        assert_eq!(path, temp_dir.join(SKILL_FILE_NAME));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), markdown);
        let canonical_license =
            std::fs::read_to_string(canonical_path.parent().unwrap().join(LICENSE_FILE_NAME))
                .unwrap();
        assert_eq!(
            std::fs::read_to_string(temp_dir.join(LICENSE_FILE_NAME)).unwrap(),
            canonical_license
        );
        assert!(canonical_license.starts_with("MIT License\n"));
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn resolves_and_writes_camera_share_skill_markdown() {
        let markdown = render_named_skill_markdown(BundledSkill::KeeppeekCameraShare);
        assert!(markdown.starts_with("---\nname: keeppeek-camera-share\n"));
        assert!(markdown.contains("get_configuration"));
        assert!(markdown.contains("createDiscussion"));
        assert!(markdown.contains("<camera_ip>"));

        let canonical_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(".agents")
            .join("skills")
            .join("keeppeek-camera-share")
            .join(SKILL_FILE_NAME);
        let canonical = std::fs::read_to_string(&canonical_path).unwrap();
        assert_eq!(markdown, canonical);

        let temp_dir = std::env::temp_dir().join(format!(
            "keeppeek-camera-share-skill-test-{}",
            uuid::Uuid::new_v4()
        ));
        let path = write_named_skill_to_dir(BundledSkill::KeeppeekCameraShare, &temp_dir).unwrap();
        assert_eq!(path, temp_dir.join(SKILL_FILE_NAME));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), markdown);
        let canonical_license =
            std::fs::read_to_string(canonical_path.parent().unwrap().join(LICENSE_FILE_NAME))
                .unwrap();
        assert_eq!(
            std::fs::read_to_string(temp_dir.join(LICENSE_FILE_NAME)).unwrap(),
            canonical_license
        );
        assert!(canonical_license.starts_with("MIT License\n"));
        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
