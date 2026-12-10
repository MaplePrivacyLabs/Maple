//! The skills that teach a task how to delegate: `/handoff`, `/committee`
//! and `/advisor`. They live in the account's skills folder, which Pi reads
//! for every task, while an external agent is switched on in Settings.

use std::fs;
use std::path::{Path, PathBuf};

use pi_coding_agent::resources::parse_frontmatter;

use crate::agent::AgentPathLayout;
use crate::agent::config::account_generated_resource_dir;

/// The `metadata.maple` frontmatter value that marks a skill file as
/// Maple's, so switching the agents off removes only what switching them on
/// wrote.
const MARKER: &str = "external-agents";
/// Where a skill names the agents Maple can start.
const AGENTS: &str = "{agents}";

const SKILLS: [(&str, &str); 3] = [
    (
        "handoff",
        include_str!("../../../resources/skills/handoff/SKILL.md"),
    ),
    (
        "committee",
        include_str!("../../../resources/skills/committee/SKILL.md"),
    ),
    (
        "advisor",
        include_str!("../../../resources/skills/advisor/SKILL.md"),
    ),
];

/// The account's skills folder, Pi's `~/.pi/agent/skills`.
fn skills_dir(paths: &AgentPathLayout, user_id: &str) -> Result<PathBuf, String> {
    Ok(account_generated_resource_dir(paths, user_id)
        .map_err(|error| error.to_string())?
        .join("skills"))
}

/// Install or remove the delegation skills so they match `enabled`. A file
/// without Maple's marker is the user's and is never changed.
pub(in crate::agent) fn sync(
    paths: &AgentPathLayout,
    user_id: &str,
    enabled: bool,
) -> Result<(), String> {
    let root = skills_dir(paths, user_id)?;
    for (name, content) in SKILLS {
        debug_assert!(is_maples(content));
        let content = content.replace(AGENTS, &super::catalog::example_names());
        let dir = root.join(name);
        let file = dir.join("SKILL.md");
        // This namespace is new and app-owned. Never follow a planted link
        // from a generated skill to an earlier app directory or user file.
        let scope = crate::maple_api::account_scope(user_id)?;
        let names = ["accounts", &scope, "skills", name];
        let verified = if enabled {
            paths
                .store()?
                .paths()
                .prepare_resource_directory(&names)
                .map_err(|error| error.to_string())?
        } else {
            let Some(directory) = paths
                .store()?
                .paths()
                .existing_resource_directory(&names)
                .map_err(|error| error.to_string())?
            else {
                continue;
            };
            directory
        };
        if verified != dir {
            return Err("Generated skill path is outside the current store".into());
        }
        match fs::symlink_metadata(&file) {
            Ok(metadata) => {
                if !metadata.is_file() || metadata.file_type().is_symlink() {
                    return Err("Generated skill must be a regular file".into());
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if metadata.nlink() != 1 {
                        return Err("Generated skill must not be a hard link".into());
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
        let installed = installed_copy(&file);
        if enabled {
            let up_to_date =
                matches!(&installed, Installed::Maples(current) if *current == content);
            if up_to_date || installed == Installed::NotMaples {
                continue;
            }
            crate::private_file::write_private_file(&file, content.as_bytes())
                .map_err(|error| format!("Failed to install the {name} skill: {error}"))?;
        } else {
            if !matches!(installed, Installed::Maples(_)) {
                continue;
            }
            fs::remove_file(&file)
                .map_err(|error| format!("Failed to remove the {name} skill: {error}"))?;
            // Only the folder Maple made; a user's extra files keep it.
            let _ = fs::remove_dir(&dir);
        }
    }
    Ok(())
}

/// What is at a skill's path now.
#[derive(Debug, PartialEq, Eq)]
enum Installed {
    Missing,
    /// A copy Maple wrote, with its content.
    Maples(String),
    /// The user's own skill, or a file Maple cannot read: never changed.
    NotMaples,
}

fn installed_copy(file: &Path) -> Installed {
    match fs::read_to_string(file) {
        Ok(current) if is_maples(&current) => Installed::Maples(current),
        Ok(_) => {
            log::warn!(
                "Leaving the user's own skill in place at {}",
                file.display()
            );
            Installed::NotMaples
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Installed::Missing,
        Err(error) => {
            log::warn!(
                "Leaving an unreadable skill in place at {}: {error}",
                file.display()
            );
            Installed::NotMaples
        }
    }
}

/// Whether a skill's frontmatter, read as Pi's skill loader reads it, sets
/// `metadata.maple` to Maple's marker. The same words in the body, inside
/// another field's text, or in frontmatter that does not parse do not make
/// it Maple's.
fn is_maples(content: &str) -> bool {
    let Ok((frontmatter, _)) = parse_frontmatter(content) else {
        return false;
    };
    frontmatter["metadata"]["maple"].as_str() == Some(MARKER)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(root: &std::path::Path) -> AgentPathLayout {
        let store = std::sync::Arc::new(
            crate::store::Store::open(crate::store::StorePaths::new(root.join("data"))).unwrap(),
        );
        AgentPathLayout::from_resource_root(store.paths().resources())
            .with_store(store)
            .with_home(Some(root.join("home")))
    }

    #[test]
    fn skills_follow_the_switch_and_leave_the_users_own_alone() {
        let temp = tempfile::tempdir().unwrap();
        let paths = layout(temp.path());
        let root = skills_dir(&paths, "user").unwrap();
        let own = root.join("advisor").join("SKILL.md");
        let scope = crate::maple_api::account_scope("user").unwrap();
        paths
            .store()
            .unwrap()
            .paths()
            .prepare_resource_directory(&["accounts", &scope, "skills", "advisor"])
            .unwrap();
        fs::write(&own, "---\nname: advisor\n---\nmine").unwrap();

        sync(&paths, "user", true).unwrap();
        let handoff = fs::read_to_string(root.join("handoff").join("SKILL.md")).unwrap();
        assert!(is_maples(&handoff));
        // The skills name the agents of the catalog, Maple's own included.
        assert!(!handoff.contains(AGENTS));
        assert!(
            handoff.contains("Grok Build, Antigravity or Maple"),
            "{handoff}"
        );
        assert!(handoff.contains("A Maple subagent (`maple`)"), "{handoff}");
        assert!(root.join("committee").join("SKILL.md").is_file());
        assert_eq!(
            fs::read_to_string(&own).unwrap(),
            "---\nname: advisor\n---\nmine"
        );
        // Installing again changes nothing.
        sync(&paths, "user", true).unwrap();

        sync(&paths, "user", false).unwrap();
        assert!(!root.join("handoff").exists());
        assert!(!root.join("committee").exists());
        assert!(own.is_file());
    }

    /// Write `bytes` as the account's `name` skill, as a user would.
    fn plant(paths: &AgentPathLayout, name: &str, bytes: &[u8]) -> PathBuf {
        let scope = crate::maple_api::account_scope("user").unwrap();
        let dir = paths
            .store()
            .unwrap()
            .paths()
            .prepare_resource_directory(&["accounts", &scope, "skills", name])
            .unwrap();
        let file = dir.join("SKILL.md");
        fs::write(&file, bytes).unwrap();
        file
    }

    /// Switch the skills on, then off, and check each file still holds its
    /// bytes after both.
    fn assert_untouched_by_both_switches(paths: &AgentPathLayout, files: &[(&Path, &[u8])]) {
        sync(paths, "user", true).unwrap();
        for (file, bytes) in files {
            assert_eq!(
                fs::read(file).unwrap(),
                *bytes,
                "{file:?} after switching on"
            );
        }
        sync(paths, "user", false).unwrap();
        for (file, bytes) in files {
            assert_eq!(
                fs::read(file).unwrap(),
                *bytes,
                "{file:?} after switching off"
            );
        }
    }

    #[test]
    fn a_skill_that_is_not_utf8_is_left_alone() {
        let temp = tempfile::tempdir().unwrap();
        let paths = layout(temp.path());
        // Marked like Maple's copy, but in Latin-1, so it cannot be read.
        let latin1 = b"---\nname: handoff\nmetadata:\n  maple: external-agents\n---\nCaf\xe9\n";
        let file = plant(&paths, "handoff", latin1);
        assert_untouched_by_both_switches(&paths, &[(&file, latin1)]);
    }

    #[test]
    fn the_marker_outside_frontmatter_does_not_make_a_skill_maples() {
        let temp = tempfile::tempdir().unwrap();
        let paths = layout(temp.path());
        let in_body = b"---\nname: committee\n---\nmaple: external-agents\n";
        let committee = plant(&paths, "committee", in_body);
        let unclosed = b"---\nname: advisor\nmaple: external-agents\n";
        let advisor = plant(&paths, "advisor", unclosed);
        assert_untouched_by_both_switches(&paths, &[(&committee, in_body), (&advisor, unclosed)]);
    }

    #[test]
    fn the_marker_inside_another_field_does_not_make_a_skill_maples() {
        let temp = tempfile::tempdir().unwrap();
        let paths = layout(temp.path());
        // Valid YAML whose description quotes the marker line, with no
        // `metadata.maple` of its own.
        let quoted = b"---\nname: committee\ndescription: |\n  Maple marks its copies with\n  maple: external-agents\n---\nmine\n";
        let committee = plant(&paths, "committee", quoted);
        // Tabs cannot indent YAML, so this frontmatter does not parse.
        let tabbed = b"---\nname: advisor\nmetadata:\n\tmaple: external-agents\n---\nmine\n";
        let advisor = plant(&paths, "advisor", tabbed);
        assert_untouched_by_both_switches(&paths, &[(&committee, quoted), (&advisor, tabbed)]);
    }

    /// An installed copy from an older build, which named only the CLI
    /// agents, is rewritten the next time the runtime starts.
    #[test]
    fn an_outdated_copy_is_rewritten_with_the_current_agents() {
        let temp = tempfile::tempdir().unwrap();
        let paths = layout(temp.path());
        sync(&paths, "user", true).unwrap();
        let file = skills_dir(&paths, "user")
            .unwrap()
            .join("committee")
            .join("SKILL.md");
        let outdated = fs::read_to_string(&file)
            .unwrap()
            .replace(", Antigravity or Maple", " or Antigravity");
        crate::private_file::write_private_file(&file, outdated.as_bytes()).unwrap();

        sync(&paths, "user", true).unwrap();
        let committee = fs::read_to_string(&file).unwrap();
        assert!(committee.contains("Antigravity or Maple"), "{committee}");
        assert!(committee.contains("with only `maple`"), "{committee}");
    }
}
