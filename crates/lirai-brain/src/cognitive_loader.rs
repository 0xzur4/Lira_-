//! Modular cognitive file loader & Sparse Skill Loader (Section 4.4 & Step 7).
//!
//! Enforces the strict Hierarchy of Authority:
//! 1. `/etc/lirai/AGENT_SYSTEM.md` (immutable root read-only guardrails — ALWAYS loaded first;
//!    in strict mode, refuses a writable/tampered policy file).
//! 2. `~/.config/lirai/brain/AGENT.md` (operational agent specification)
//! 3. `~/.config/lirai/brain/SOUL.md` (voice persona & style)
//! 4. `~/.config/lirai/brain/skills/*/SKILL.md` (**Sparse Skill Loading**: injects ONLY the
//!    1–2 skills whose YAML frontmatter `match_apps` matches the active app class!)
//! 5. `~/.config/lirai/brain/USER.md` (user preferences)

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use chrono::Utc;
use lirai_proto::DEFAULT_AGENT_SYSTEM_PATH;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Default maximum number of active skills injected per prompt (Sparse Skill Loading).
pub const DEFAULT_MAX_ACTIVE_SKILLS: usize = 2;

/// Errors raised while loading or validating cognitive markdown files.
#[derive(Debug, Error)]
pub enum CognitiveError {
    #[error("Immutable system guardrails file not found: {0}")]
    SystemPolicyMissing(PathBuf),

    #[error("SECURITY VIOLATION: immutable AGENT_SYSTEM.md at {0} is writable (tampered permissions)")]
    SystemPolicyWritable(PathBuf),

    #[error("Immutable AGENT_SYSTEM.md at {0} is empty")]
    SystemPolicyEmpty(PathBuf),

    #[error("I/O error reading {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Cognitive state lock poisoned")]
    LockPoisoned,
}

/// Configuration paths and policy enforcement options for [`CognitiveLoader`].
#[derive(Debug, Clone)]
pub struct CognitiveConfig {
    /// Immutable system guardrails path (default `/etc/lirai/AGENT_SYSTEM.md`).
    pub system_policy_path: PathBuf,
    /// User-editable cognitive config directory (default `~/.config/lirai/brain`).
    pub user_cognition_dir: PathBuf,
    /// When `true`, refuses to load `AGENT_SYSTEM.md` if it is writable by user/group/other.
    pub strict_immutable_check: bool,
    /// Maximum number of sparse skills injected for an active application (1–2).
    pub max_active_skills: usize,
}

impl Default for CognitiveConfig {
    fn default() -> Self {
        let home = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir().join("lirai-home"));
        Self {
            system_policy_path: PathBuf::from(DEFAULT_AGENT_SYSTEM_PATH),
            user_cognition_dir: home.join(".config").join("lirai").join("brain"),
            strict_immutable_check: true,
            max_active_skills: DEFAULT_MAX_ACTIVE_SKILLS,
        }
    }
}

/// Parsed sparse skill loaded from `skills/<skill>/SKILL.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparseSkill {
    pub name: String,
    pub match_apps: Vec<String>,
    pub path: PathBuf,
    pub body: String,
}

impl SparseSkill {
    /// Returns `true` if `active_app_class` matches any app identifier in `match_apps`.
    #[must_use]
    pub fn matches_app(&self, active_app_class: &str) -> bool {
        let needle = active_app_class.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return false;
        }
        self.match_apps.iter().any(|candidate| {
            let app = candidate.trim().to_ascii_lowercase();
            if app.is_empty() {
                return false;
            }
            if needle == app {
                return true;
            }
            // Match reverse-DNS desktop IDs or hyphen/dot-delimited app classes
            // e.g. "org.blender.Blender" matches "blender", "davinci-resolve" matches "resolve"
            needle
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
                .any(|seg| seg == app || seg.split('-').any(|part| part == app))
        })
    }
}

/// Immutable snapshot of all loaded cognitive documents and parsed sparse skills.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CognitiveSnapshot {
    pub agent_system: String,
    pub agent_system_path: PathBuf,
    pub agent_system_read_only: bool,
    pub agent_md: String,
    pub soul_md: String,
    pub user_md: String,
    pub skills: Vec<SparseSkill>,
    pub loaded_at: String,
}

/// Assembled system prompt ready for `reflex_slm.rs` alongside metadata on injected skills.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssembledSystemPrompt {
    pub prompt: String,
    pub active_app: Option<String>,
    pub injected_skill_names: Vec<String>,
    pub system_policy_read_only: bool,
}

/// Live-reloadable cognitive loader enforcing immutable `AGENT_SYSTEM.md` + Sparse Skill Loading.
#[derive(Debug, Clone)]
pub struct CognitiveLoader {
    config: CognitiveConfig,
    snapshot: Arc<RwLock<CognitiveSnapshot>>,
}

impl CognitiveLoader {
    /// Loads and validates all cognitive documents from disk.
    pub fn load(config: CognitiveConfig) -> Result<Self, CognitiveError> {
        let snap = Self::read_from_disk(&config)?;
        Ok(Self {
            config,
            snapshot: Arc::new(RwLock::new(snap)),
        })
    }

    /// Re-reads all cognitive files and skills from disk (`reload_cognition` IPC action).
    pub fn reload_cognition(&self) -> Result<CognitiveSnapshot, CognitiveError> {
        let fresh = Self::read_from_disk(&self.config)?;
        let mut guard = self.snapshot.write().map_err(|_| CognitiveError::LockPoisoned)?;
        *guard = fresh.clone();
        Ok(fresh)
    }

    /// Returns a cloned copy of the currently loaded [`CognitiveSnapshot`].
    pub fn snapshot(&self) -> Result<CognitiveSnapshot, CognitiveError> {
        let guard = self.snapshot.read().map_err(|_| CognitiveError::LockPoisoned)?;
        Ok(guard.clone())
    }

    /// Selects ONLY the skills (at most `max_active_skills`, default 2) matching `active_app_class`.
    pub fn select_sparse_skills(
        &self,
        active_app_class: Option<&str>,
    ) -> Result<Vec<SparseSkill>, CognitiveError> {
        let guard = self.snapshot.read().map_err(|_| CognitiveError::LockPoisoned)?;
        let Some(app) = active_app_class else {
            return Ok(Vec::new());
        };
        let mut matched: Vec<SparseSkill> = guard
            .skills
            .iter()
            .filter(|skill| skill.matches_app(app))
            .cloned()
            .collect();
        matched.sort_by(|a, b| a.name.cmp(&b.name));
        matched.truncate(self.config.max_active_skills.max(1));
        Ok(matched)
    }

    /// Assembles the hierarchical system prompt with `AGENT_SYSTEM.md` strictly FIRST
    /// and ONLY the 1–2 sparse skills matching `active_app_class`.
    pub fn build_system_prompt(
        &self,
        active_app_class: Option<&str>,
    ) -> Result<AssembledSystemPrompt, CognitiveError> {
        let guard = self.snapshot.read().map_err(|_| CognitiveError::LockPoisoned)?;
        let mut selected: Vec<&SparseSkill> = match active_app_class {
            Some(app) => guard.skills.iter().filter(|s| s.matches_app(app)).collect(),
            None => Vec::new(),
        };
        selected.sort_by(|a, b| a.name.cmp(&b.name));
        selected.truncate(self.config.max_active_skills.max(1));

        let mut sections = Vec::with_capacity(6);
        sections.push(format!(
            "=== IMMUTABLE SYSTEM GUARDRAILS (ROOT READ-ONLY) ===\n{}",
            guard.agent_system.trim()
        ));

        if !guard.agent_md.trim().is_empty() {
            sections.push(format!(
                "=== OPERATIONAL AGENT SPEC (AGENT.md) ===\n{}",
                guard.agent_md.trim()
            ));
        }

        if !guard.soul_md.trim().is_empty() {
            sections.push(format!(
                "=== PERSONA & VOICE STYLE (SOUL.md) ===\n{}",
                guard.soul_md.trim()
            ));
        }

        let mut injected_skill_names = Vec::with_capacity(selected.len());
        if !selected.is_empty() {
            let mut skill_block = String::from("=== ACTIVE SPARSE SKILLS ===\n");
            for skill in &selected {
                injected_skill_names.push(skill.name.clone());
                skill_block.push_str(&format!(
                    "\n[SKILL: {}]\n{}\n",
                    skill.name,
                    skill.body.trim()
                ));
            }
            sections.push(skill_block);
        }

        if !guard.user_md.trim().is_empty() {
            sections.push(format!(
                "=== USER PREFERENCES (USER.md) ===\n{}",
                guard.user_md.trim()
            ));
        }

        Ok(AssembledSystemPrompt {
            prompt: sections.join("\n\n"),
            active_app: active_app_class.map(String::from),
            injected_skill_names,
            system_policy_read_only: guard.agent_system_read_only,
        })
    }

    fn read_from_disk(config: &CognitiveConfig) -> Result<CognitiveSnapshot, CognitiveError> {
        let sys_path = &config.system_policy_path;
        if !sys_path.exists() {
            return Err(CognitiveError::SystemPolicyMissing(sys_path.clone()));
        }

        let is_read_only = is_path_read_only(sys_path).map_err(|source| CognitiveError::Io {
            path: sys_path.clone(),
            source,
        })?;

        if config.strict_immutable_check && !is_read_only {
            return Err(CognitiveError::SystemPolicyWritable(sys_path.clone()));
        }

        let agent_system = std::fs::read_to_string(sys_path).map_err(|source| CognitiveError::Io {
            path: sys_path.clone(),
            source,
        })?;
        if agent_system.trim().is_empty() {
            return Err(CognitiveError::SystemPolicyEmpty(sys_path.clone()));
        }

        let agent_md = read_optional_file(&config.user_cognition_dir.join("AGENT.md"))?;
        let soul_md = read_optional_file(&config.user_cognition_dir.join("SOUL.md"))?;
        let user_md = read_optional_file(&config.user_cognition_dir.join("USER.md"))?;
        let skills = load_skills_dir(&config.user_cognition_dir.join("skills"))?;

        Ok(CognitiveSnapshot {
            agent_system,
            agent_system_path: sys_path.clone(),
            agent_system_read_only: is_read_only,
            agent_md,
            soul_md,
            user_md,
            skills,
            loaded_at: Utc::now().to_rfc3339(),
        })
    }
}

/// Checks whether a file is strictly read-only across Unix (`mode & 0o222 == 0`) and Windows.
pub fn is_path_read_only(path: &Path) -> std::io::Result<bool> {
    let meta = std::fs::metadata(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode();
        Ok((mode & 0o222) == 0)
    }
    #[cfg(not(unix))]
    {
        Ok(meta.permissions().readonly())
    }
}

fn read_optional_file(path: &Path) -> Result<String, CognitiveError> {
    if !path.exists() {
        return Ok(String::new());
    }
    std::fs::read_to_string(path).map_err(|source| CognitiveError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn load_skills_dir(skills_dir: &Path) -> Result<Vec<SparseSkill>, CognitiveError> {
    if !skills_dir.exists() {
        return Ok(Vec::new());
    }

    let mut skills = Vec::new();
    let entries = std::fs::read_dir(skills_dir).map_err(|source| CognitiveError::Io {
        path: skills_dir.to_path_buf(),
        source,
    })?;

    for entry in entries {
        let entry = entry.map_err(|source| CognitiveError::Io {
            path: skills_dir.to_path_buf(),
            source,
        })?;
        let dir_path = entry.path();
        if !dir_path.is_dir() {
            continue;
        }
        let skill_file = dir_path.join("SKILL.md");
        if !skill_file.is_file() {
            continue;
        }
        let raw = std::fs::read_to_string(&skill_file).map_err(|source| CognitiveError::Io {
            path: skill_file.clone(),
            source,
        })?;
        let fallback_name = dir_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("unnamed-skill");
        skills.push(parse_skill_markdown(&raw, &skill_file, fallback_name));
    }

    skills.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(skills)
}

/// Parses a `SKILL.md` file with YAML frontmatter (`name` and `match_apps`).
#[must_use]
pub fn parse_skill_markdown(raw: &str, path: &Path, fallback_name: &str) -> SparseSkill {
    let normalized = raw.replace("\r\n", "\n");
    let trimmed = normalized.trim_start();

    let (frontmatter, body) = if let Some(after_open) = trimmed.strip_prefix("---\n") {
        if let Some(close_idx) = after_open.find("\n---") {
            let fm = &after_open[..close_idx];
            let rest = &after_open[close_idx + 4..];
            let body = rest.strip_prefix('\n').unwrap_or(rest).to_string();
            (Some(fm), body)
        } else {
            (None, normalized)
        }
    } else {
        (None, normalized)
    };

    let mut name = fallback_name.to_string();
    let mut match_apps: Vec<String> = Vec::new();

    if let Some(fm) = frontmatter {
        let mut reading_list_for_match_apps = false;
        for line in fm.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if reading_list_for_match_apps {
                if let Some(item) = line.strip_prefix('-') {
                    let cleaned = unquote(item.trim());
                    if !cleaned.is_empty() {
                        match_apps.push(cleaned);
                    }
                    continue;
                } else {
                    reading_list_for_match_apps = false;
                }
            }

            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim();
                let val = v.trim();
                match key {
                    "name" => {
                        let parsed = unquote(val);
                        if !parsed.is_empty() {
                            name = parsed;
                        }
                    }
                    "match_apps" => {
                        if val.is_empty() {
                            reading_list_for_match_apps = true;
                        } else {
                            match_apps.extend(parse_inline_yaml_list(val));
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    SparseSkill {
        name,
        match_apps,
        path: path.to_path_buf(),
        body,
    }
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    if (s.starts_with('"') && s.ends_with('"') && s.len() >= 2)
        || (s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2)
    {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

fn parse_inline_yaml_list(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    inner
        .split(',')
        .map(unquote)
        .filter(|s| !s.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn set_readonly(path: &Path, readonly: bool) {
        let mut perms = std::fs::metadata(path).expect("meta").permissions();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            perms.set_mode(if readonly { 0o444 } else { 0o644 });
        }
        #[cfg(not(unix))]
        {
            perms.set_readonly(readonly);
        }
        std::fs::set_permissions(path, perms).expect("set perms");
    }

    #[test]
    fn immutable_policy_loaded_first_and_sparse_skill_filtering() {
        let dir = tempdir().expect("tempdir");
        let sys_file = dir.path().join("AGENT_SYSTEM.md");
        let user_dir = dir.path().join("brain");
        let creative_dir = user_dir.join("skills").join("creative-studio");
        let seclab_dir = user_dir.join("skills").join("seclab-whitehat");
        std::fs::create_dir_all(&creative_dir).unwrap();
        std::fs::create_dir_all(&seclab_dir).unwrap();

        std::fs::write(
            &sys_file,
            "# LIRAI OS IMMUTABLE SYSTEM GUARDRAILS\n1. Tier 1 -> Tier 2 -> Tier 3\n",
        )
        .unwrap();
        std::fs::write(user_dir.join("SOUL.md"), "# LIRAI SOUL\nRingkas dan cepat.\n").unwrap();
        std::fs::write(user_dir.join("AGENT.md"), "# AGENT\nObserve Think Act Verify\n").unwrap();
        std::fs::write(user_dir.join("USER.md"), "# USER\nBahasa Indonesia\n").unwrap();

        std::fs::write(
            creative_dir.join("SKILL.md"),
            "---\nname: creative-studio\nmatch_apps: [\"blender\", \"resolve\", \"krita\"]\n---\n# Creative Studio\nUse bpy for batch jobs.\n",
        )
        .unwrap();
        std::fs::write(
            seclab_dir.join("SKILL.md"),
            "---\nname: seclab-whitehat\nmatch_apps: [\"seclab\", \"burpsuite\", \"nmap\"]\n---\n# SecLab\nEnforce nftables scope.\n",
        )
        .unwrap();

        // 1. Tampered (writable) AGENT_SYSTEM.md MUST be refused in strict mode
        set_readonly(&sys_file, false);
        let cfg = CognitiveConfig {
            system_policy_path: sys_file.clone(),
            user_cognition_dir: user_dir.clone(),
            strict_immutable_check: true,
            max_active_skills: 2,
        };
        let err = CognitiveLoader::load(cfg.clone()).unwrap_err();
        assert!(matches!(err, CognitiveError::SystemPolicyWritable(_)));

        // 2. Make AGENT_SYSTEM.md read-only -> loads cleanly
        set_readonly(&sys_file, true);
        let loader = CognitiveLoader::load(cfg).expect("load read-only policy");

        let assembled = loader
            .build_system_prompt(Some("blender"))
            .expect("build prompt");

        // Immutable AGENT_SYSTEM.md MUST come first
        let sys_pos = assembled
            .prompt
            .find("LIRAI OS IMMUTABLE SYSTEM GUARDRAILS")
            .expect("system policy present");
        let soul_pos = assembled
            .prompt
            .find("LIRAI SOUL")
            .expect("soul present");
        let skill_pos = assembled
            .prompt
            .find("[SKILL: creative-studio]")
            .expect("creative-studio present");
        assert!(sys_pos < soul_pos && soul_pos < skill_pos);

        // Sparse Skill Loading: ONLY creative-studio injected, NOT seclab-whitehat!
        assert_eq!(assembled.injected_skill_names, vec!["creative-studio"]);
        assert!(assembled.prompt.contains("Use bpy for batch jobs."));
        assert!(!assembled.prompt.contains("seclab-whitehat"));
        assert!(!assembled.prompt.contains("Enforce nftables scope."));

        // Live reload_cognition picks up SOUL.md edits immediately
        std::fs::write(
            user_dir.join("SOUL.md"),
            "# LIRAI SOUL\nGaya baru: sangat ramah.\n",
        )
        .unwrap();
        loader.reload_cognition().expect("reload cognition");
        let reloaded = loader.build_system_prompt(Some("nmap")).expect("prompt 2");
        assert!(reloaded.prompt.contains("Gaya baru: sangat ramah."));
        assert_eq!(reloaded.injected_skill_names, vec!["seclab-whitehat"]);
        assert!(!reloaded.prompt.contains("creative-studio"));

        // Restore writable bit so tempdir cleanup succeeds cleanly on Windows
        set_readonly(&sys_file, false);
    }
}
