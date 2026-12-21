use std::path::PathBuf;

use crate::cli::{ConfigCommand, ConfigOptions};
use crate::config;
use crate::config::source;

pub fn run(options: ConfigOptions) -> i32 {
    match options.command {
        ConfigCommand::Check(options) => run_check(options.config_file),
    }
}

fn run_check(explicit_path: Option<PathBuf>) -> i32 {
    let source = match source::discover(explicit_path) {
        Ok(Some(source)) => source,
        Ok(None) => {
            eprintln!("No Nebula configuration file was found.");
            return 1;
        },
        Err(error) => {
            eprintln!("Configuration discovery failed: {error}");
            return 1;
        },
    };

    match config::load_source(&source) {
        Ok(loaded) => {
            println!("Configuration is valid: {}", source.primary_path.display());
            for path in &loaded.config.config_paths {
                if path != &source.primary_path {
                    println!("  module: {}", path.display());
                }
            }
            0
        },
        Err(error) => {
            eprintln!("{}: {error}", source.primary_path.display());
            1
        },
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn check_accepts_valid_toml_and_rejects_invalid_toml() {
        let temp = tempfile::tempdir().unwrap();
        let valid = temp.path().join("valid.toml");
        let invalid = temp.path().join("invalid.toml");
        fs::write(&valid, "[scrolling]\nhistory = 321\n").unwrap();
        fs::write(&invalid, "[windwo\n").unwrap();
        assert_eq!(run_check(Some(valid)), 0);
        assert_eq!(run_check(Some(invalid)), 1);
    }

    #[test]
    fn check_rejects_legacy_lua_explicitly() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("nebula.lua");
        fs::write(&path, "return {}").unwrap();
        assert_eq!(run_check(Some(path)), 1);
    }
}
