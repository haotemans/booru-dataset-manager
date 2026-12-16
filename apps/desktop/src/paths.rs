use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
};

static DATA_DIRECTORY: OnceLock<PathBuf> = OnceLock::new();
static CATALOG_RESTART: OnceLock<Option<PathBuf>> = OnceLock::new();

pub fn window_title() -> &'static str {
    if DATA_DIRECTORY.get().is_some() {
        "Booru Dataset Manager · 已接收图库"
    } else {
        "Booru Dataset Manager"
    }
}

pub fn project_root() -> PathBuf {
    let executable = std::env::current_exe().ok();
    project_root_for(executable.as_deref())
}

fn project_root_for(executable: Option<&Path>) -> PathBuf {
    // A portable package must never inherit a nearby development catalog.
    executable
        .and_then(|path| portable_root(path).or_else(|| repository_root(path)))
        .or_else(|| executable.and_then(Path::parent).map(Path::to_owned))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn portable_root(executable: &Path) -> Option<PathBuf> {
    let directory = executable.parent()?;
    directory
        .join("portable.flag")
        .is_file()
        .then(|| directory.to_owned())
}

fn repository_root(executable: &Path) -> Option<PathBuf> {
    executable
        .parent()?
        .ancestors()
        .find(|directory| {
            directory.join("Cargo.toml").is_file() && directory.join("apps/desktop").is_dir()
        })
        .map(Path::to_owned)
}

pub fn data_directory() -> PathBuf {
    DATA_DIRECTORY
        .get()
        .cloned()
        .unwrap_or_else(|| project_root().join("data"))
}

pub fn set_received_data_directory(directory: PathBuf) -> Result<(), &'static str> {
    validate_received_directory(&directory)?;
    DATA_DIRECTORY
        .set(directory)
        .map_err(|_| "The data directory was already selected.")
}

fn validate_received_directory(directory: &Path) -> Result<(), &'static str> {
    if !directory.is_absolute()
        || !directory.join("catalog.sqlite3").is_file()
        || !directory.join("library").is_dir()
    {
        return Err("The received catalog or library directory is unavailable.");
    }
    Ok(())
}

pub fn viewing_received_catalog() -> bool {
    DATA_DIRECTORY.get().is_some()
}

pub fn request_catalog_restart(directory: Option<PathBuf>) -> Result<(), &'static str> {
    if let Some(directory) = &directory {
        validate_received_directory(directory)?;
    }
    CATALOG_RESTART
        .set(directory)
        .map_err(|_| "图库切换已排队。")
}

pub fn catalog_restart() -> Option<&'static Option<PathBuf>> {
    CATALOG_RESTART.get()
}

pub fn library_directory() -> PathBuf {
    data_directory().join("library")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn portable_marker_takes_precedence_over_repository_discovery() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(directory.path().join("apps/desktop")).unwrap();
        std::fs::write(directory.path().join("Cargo.toml"), "").unwrap();
        let portable = directory.path().join("dist/portable");
        std::fs::create_dir_all(&portable).unwrap();
        let executable = portable.join("bdm-desktop.exe");
        assert!(portable_root(&executable).is_none());
        assert_eq!(
            repository_root(&executable),
            Some(directory.path().to_owned())
        );
        std::fs::write(portable.join("portable.flag"), "").unwrap();
        assert_eq!(portable_root(&executable), Some(portable.clone()));
        assert_eq!(project_root_for(Some(&executable)), portable);
    }
    #[test]
    fn development_defaults_stay_in_repository() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(repo.path().join("apps/desktop")).unwrap();
        std::fs::write(repo.path().join("Cargo.toml"), "").unwrap();
        let build_exe = repo.path().join("target/debug/bdm-desktop.exe");
        assert_eq!(project_root_for(Some(&build_exe)), repo.path());

        // Cargo may place this test binary outside the source tree. Verify both
        // the production fallback and that the app uses the selected data root.
        let external = tempfile::tempdir().unwrap();
        let standalone_exe = external.path().join("bdm-desktop.exe");
        assert_eq!(project_root_for(Some(&standalone_exe)), external.path());
        let root = project_root();
        assert_eq!(data_directory(), root.join("data"));
        assert_eq!(library_directory(), root.join("data/library"));
        let app =
            crate::app::BdmApp::from_preferences(crate::model::Preferences::default(), false, None);
        assert_eq!(PathBuf::from(app.prefs.root), library_directory());
        assert_eq!(app.root_draft, library_directory().display().to_string());
    }
}
