use crate::domain::{DoctorFinding, ProjectMetadata, Severity};
use crate::{invalid, operation};
use std::collections::{BTreeMap, HashMap};
use std::sync::RwLock;
use xcmcp_core::ToolError;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BuildConfiguration {
    pub name: String,
    pub platforms: BTreeMap<String, PlatformSettings>,
}
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PlatformSettings {
    pub common: BTreeMap<String, String>,
    pub output: BTreeMap<String, String>,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectConfig {
    pub active_configuration: String,
    pub active_platform: String,
    pub configurations: Vec<BuildConfiguration>,
}

impl ProjectConfig {
    pub fn set_active(&mut self, configuration: &str, platform: &str) -> Result<(), ToolError> {
        let matching: Vec<_> = self
            .configurations
            .iter()
            .filter(|c| c.name == configuration)
            .collect();
        if matching.len() != 1 {
            return Err(invalid("Configuration must exist uniquely"));
        }
        if !matching[0].platforms.contains_key(platform) {
            return Err(invalid("Configuration has no requested platform"));
        }
        self.active_configuration = configuration.to_owned();
        self.active_platform = platform.to_owned();
        Ok(())
    }
}

pub fn project_doctor(project: &ProjectMetadata) -> Vec<DoctorFinding> {
    let mut findings = Vec::new();
    if project.file.is_empty() {
        findings.push(finding(
            Severity::Error,
            "project.path_missing",
            "Project file path is missing",
        ));
    }
    if project.name.trim().is_empty() {
        findings.push(finding(
            Severity::Warning,
            "project.name_missing",
            "Project name is empty",
        ));
    }
    if project.configuration.is_empty() {
        findings.push(finding(
            Severity::Warning,
            "project.configuration_missing",
            "No active build configuration is selected",
        ));
    }
    if project.platform.is_empty() {
        findings.push(finding(
            Severity::Warning,
            "project.platform_missing",
            "No active build platform is selected",
        ));
    }
    findings
}
fn finding(severity: Severity, code: &str, message: &str) -> DoctorFinding {
    DoctorFinding {
        severity,
        code: code.into(),
        message: message.into(),
    }
}

pub trait ProjectConfigStore: Send + Sync {
    fn load(&self, project_file: &str) -> Result<ProjectConfig, ToolError>;
    fn save(&self, project_file: &str, config: &ProjectConfig) -> Result<(), ToolError>;
}

/// In-memory fixture adapter useful for offline tests; it is not an IDE/project parser.
#[derive(Default)]
pub struct MemoryProjectConfigStore {
    values: RwLock<HashMap<String, ProjectConfig>>,
}
impl MemoryProjectConfigStore {
    pub fn insert_fixture(&self, path: String, config: ProjectConfig) -> Result<(), ToolError> {
        if path.is_empty() {
            return Err(invalid("Project path is empty"));
        }
        self.values
            .write()
            .map_err(|_| operation("Project config store unavailable"))?
            .insert(path, config);
        Ok(())
    }
}
impl ProjectConfigStore for MemoryProjectConfigStore {
    fn load(&self, project_file: &str) -> Result<ProjectConfig, ToolError> {
        self.values
            .read()
            .map_err(|_| operation("Project config store unavailable"))?
            .get(project_file)
            .cloned()
            .ok_or_else(|| operation("Project configuration not found"))
    }
    fn save(&self, project_file: &str, config: &ProjectConfig) -> Result<(), ToolError> {
        if project_file.is_empty() {
            return Err(invalid("Project path is empty"));
        }
        self.values
            .write()
            .map_err(|_| operation("Project config store unavailable"))?
            .insert(project_file.to_owned(), config.clone());
        Ok(())
    }
}

#[derive(Default)]
pub struct SnapshotCache<T: Clone> {
    values: RwLock<HashMap<String, T>>,
}
impl<T: Clone> SnapshotCache<T> {
    pub fn get(&self, key: &str) -> Result<Option<T>, ToolError> {
        Ok(self
            .values
            .read()
            .map_err(|_| operation("Snapshot cache unavailable"))?
            .get(key)
            .cloned())
    }
    pub fn insert(&self, key: String, value: T) -> Result<(), ToolError> {
        if key.is_empty() {
            return Err(invalid("Snapshot key is empty"));
        }
        self.values
            .write()
            .map_err(|_| operation("Snapshot cache unavailable"))?
            .insert(key, value);
        Ok(())
    }
    pub fn invalidate(&self, key: &str) -> Result<(), ToolError> {
        self.values
            .write()
            .map_err(|_| operation("Snapshot cache unavailable"))?
            .remove(key);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn active_config_requires_exact_platform_and_cache_invalidates() {
        let config = ProjectConfig {
            active_configuration: "Debug".into(),
            active_platform: "x64".into(),
            configurations: vec![BuildConfiguration {
                name: "Debug".into(),
                platforms: BTreeMap::from([("x64".into(), PlatformSettings::default())]),
            }],
        };
        let store = MemoryProjectConfigStore::default();
        store
            .insert_fixture("project.xcproj".into(), config.clone())
            .unwrap();
        let mut loaded = store.load("project.xcproj").unwrap();
        assert!(loaded.set_active("Debug", "x86").is_err());
        loaded.set_active("Debug", "x64").unwrap();
        assert_eq!(loaded, config);
        let cache = SnapshotCache::default();
        cache.insert("p".into(), 7).unwrap();
        assert_eq!(cache.get("p").unwrap(), Some(7));
        cache.invalidate("p").unwrap();
        assert_eq!(cache.get("p").unwrap(), None);
    }
}
