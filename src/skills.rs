use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::json;

use crate::provider::types::ToolDef;

pub const READ_SKILL_TOOL: &str = "read_skill";

#[derive(Debug, Deserialize)]
struct Frontmatter {
    name: Option<String>,
    description: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
}

#[derive(Debug, Default)]
pub struct SkillSet {
    skills: Vec<Skill>,
}

impl SkillSet {
    /// Scans each directory for `<skill-name>/SKILL.md`, parsing only frontmatter.
    pub fn load(dirs: &[PathBuf], warn: impl Fn(&str)) -> Self {
        let mut skills: Vec<Skill> = Vec::new();
        for dir in dirs {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let skill_md = entry.path().join("SKILL.md");
                if !skill_md.is_file() {
                    continue;
                }
                match parse_skill(&skill_md) {
                    Ok(skill) => {
                        // First occurrence wins on name collision
                        if !skills.iter().any(|s| s.name == skill.name) {
                            skills.push(skill);
                        }
                    }
                    Err(e) => warn(&format!("skill {}: {e:#}", skill_md.display())),
                }
            }
        }
        skills.sort_by(|a, b| a.name.cmp(&b.name));
        Self { skills }
    }

    pub fn is_empty(&self) -> bool {
        self.skills.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Skill> {
        self.skills.iter()
    }

    /// Skill list injected into the system prompt (progressive disclosure: only
    /// name + description here; full content is fetched via the read_skill tool).
    pub fn system_prompt_section(&self) -> String {
        if self.skills.is_empty() {
            return String::new();
        }
        let mut s = String::from(
            "\n\n# Skills\n\
             The following skills are available. When a task matches a skill's \
             description, call the `read_skill` tool with its name FIRST, then \
             follow the returned instructions.\n\n",
        );
        for skill in &self.skills {
            s.push_str(&format!("- {}: {}\n", skill.name, skill.description));
        }
        s
    }

    pub fn read_skill_tool_def(&self) -> ToolDef {
        ToolDef {
            name: READ_SKILL_TOOL.into(),
            description: "Read the full instructions of an available skill. \
                          Call this before performing a task covered by a skill."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "description": "Name of the skill to read",
                    }
                },
                "required": ["name"],
            }),
        }
    }

    pub fn read_skill(&self, name: &str) -> Result<String> {
        let skill = self
            .skills
            .iter()
            .find(|s| s.name == name)
            .with_context(|| format!("unknown skill: {name}"))?;
        std::fs::read_to_string(&skill.path)
            .with_context(|| format!("reading {}", skill.path.display()))
    }
}

fn parse_skill(path: &Path) -> Result<Skill> {
    let raw = std::fs::read_to_string(path)?;
    let fm = extract_frontmatter(&raw).context("missing YAML frontmatter")?;
    let fm: Frontmatter = serde_yaml::from_str(fm).context("invalid frontmatter YAML")?;
    let name = fm
        .name
        .or_else(|| {
            path.parent()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
        })
        .context("skill has no name")?;
    Ok(Skill {
        name,
        description: fm.description.unwrap_or_default(),
        path: path.to_path_buf(),
    })
}

fn extract_frontmatter(raw: &str) -> Option<&str> {
    let rest = raw.strip_prefix("---")?;
    let end = rest.find("\n---")?;
    Some(&rest[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempdir::TempDir;

    #[test]
    fn loads_skill_frontmatter() {
        let dir = TempDir::new("rs-cli-skill-test").unwrap();
        let skill_dir = dir.path().join("my-skill");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: demo\ndescription: A demo skill\n---\n\nDo the thing.\n",
        )
        .unwrap();

        let set = SkillSet::load(&[PathBuf::from(dir.path())], |_| {});
        let skills: Vec<_> = set.iter().collect();
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "demo");
        assert_eq!(skills[0].description, "A demo skill");
        assert!(set.read_skill("demo").unwrap().contains("Do the thing."));
    }

    #[test]
    fn system_prompt_lists_skills() {
        let dir = TempDir::new("rs-cli-skill-prompt").unwrap();
        let skill_dir = dir.path().join("greet");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: greet\ndescription: Greeting rules\n---\n",
        )
        .unwrap();
        let set = SkillSet::load(&[PathBuf::from(dir.path())], |_| {});
        assert!(set.system_prompt_section().contains("greet"));
        assert!(set.system_prompt_section().contains("read_skill"));
    }
}
