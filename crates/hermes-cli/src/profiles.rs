use std::path::Path;

/// `--profile NAME`: point `HERMES_HOME` at `<root>/profiles/NAME`, with its own
/// config, sessions and skills. `default` is the root home.
pub fn use_profile(name: &str) -> Result<(), String> {
    let home = hermes_config::hermes_home();
    let root = hermes_config::root_home(&home);
    // The name becomes part of a path.
    let plain = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    let dir = match name {
        "default" => root.to_path_buf(),
        _ => root.join("profiles").join(name),
    };
    if !plain || !dir.is_dir() {
        return Err(format!(
            "profile '{name}' does not exist under {}",
            root.join("profiles").display()
        ));
    }
    std::env::set_var("HERMES_HOME", dir);
    Ok(())
}

pub fn list_profiles(config_dir: &Path) -> Vec<String> {
    let profiles = config_dir.join("profiles");
    let Ok(entries) = std::fs::read_dir(profiles) else {
        return vec![];
    };
    entries
        .flatten()
        .filter_map(|e| {
            e.path()
                .file_stem()
                .and_then(|s| s.to_str())
                .map(|s| s.to_string())
        })
        .collect()
}
