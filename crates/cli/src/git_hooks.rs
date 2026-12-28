use anyhow::Result;
use std::path::{Path, PathBuf};

/// The hook script content. The marker identifies hooks managed by PortPilot.
pub const POST_CHECKOUT_HOOK: &str = r#"#!/bin/sh
# portpilot git hook v1
# Installed by: portpilot git install
# Remove with:  portpilot git uninstall

# Git passes 1 for a branch checkout and 0 for a file checkout.
if [ "${3:-0}" != "1" ]; then
    exit 0
fi

if ! command -v portpilot >/dev/null 2>&1; then
    exit 0
fi

# Port checks are advisory and must never break checkout.
portpilot git check --quiet || true
exit 0
"#;

/// Resolve the absolute Git directory from the current working directory.
pub fn git_dir_from_cwd() -> Result<PathBuf> {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "--absolute-git-dir"])
        .output()?;
    if !output.status.success() {
        anyhow::bail!("not in a git repository");
    }
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if path.is_empty() {
        anyhow::bail!("git returned an empty git directory");
    }
    Ok(PathBuf::from(path))
}

/// Install or overwrite a hook file.
pub fn install_hook(hooks_dir: &Path, name: &str, content: &str, force: bool) -> Result<()> {
    std::fs::create_dir_all(hooks_dir)?;
    let path = hooks_dir.join(name);

    if let Ok(meta) = std::fs::symlink_metadata(&path) {
        if meta.file_type().is_symlink() {
            anyhow::bail!(
                "{} is a symlink — refusing to overwrite (remove it manually first)",
                path.display()
            );
        }
        if meta.is_dir() {
            anyhow::bail!("{} is a directory — refusing to overwrite", path.display());
        }
        let existing = std::fs::read_to_string(&path).unwrap_or_default();
        let ours = existing.contains("# portpilot git hook v1");
        if !ours && !force {
            anyhow::bail!(
                "hook {} already exists and wasn't created by portpilot — use --force to overwrite",
                name
            );
        }
    }

    std::fs::write(&path, content)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&path)?.permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms)?;
    }

    Ok(())
}

/// Remove a hook only when its PortPilot marker is present.
pub fn uninstall_hook(hooks_dir: &Path, name: &str) -> Result<bool> {
    let path = hooks_dir.join(name);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    if meta.file_type().is_symlink() {
        anyhow::bail!("{} is a symlink — refusing to remove", path.display());
    }
    let content = std::fs::read_to_string(&path).unwrap_or_default();
    if !content.contains("# portpilot git hook v1") {
        anyhow::bail!("hook {} wasn't created by portpilot — refusing to remove", name);
    }
    std::fs::remove_file(&path)?;
    Ok(true)
}

/// Return true only for a regular file carrying our exact hook marker.
pub fn is_installed(hooks_dir: &Path, name: &str) -> bool {
    let path = hooks_dir.join(name);
    if !std::fs::symlink_metadata(&path).map(|meta| meta.is_file()).unwrap_or(false) {
        return false;
    }
    std::fs::read_to_string(&path)
        .map(|content| content.contains("# portpilot git hook v1"))
        .unwrap_or(false)
}
