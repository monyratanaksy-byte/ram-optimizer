//! "What's using this?" in Explorer's right-click menu for files and
//! folders. It starts RAM Optimizer with `--unlock "<path>"`. Per user, so no
//! admin rights needed, and removed again when turned off or uninstalled.

use super::registry::{RegKey, Root};

const VERB: &str = "RAMOptimizer.WhatsUsingThis";
const PARENTS: [&str; 2] = [r"Software\Classes\*\shell", r"Software\Classes\Directory\shell"];

pub fn is_enabled() -> bool {
    RegKey::open(Root::CurrentUser, &format!(r"{}\{VERB}\command", PARENTS[0])).is_some()
}

pub fn set_enabled(enabled: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe = exe.to_string_lossy();
    for parent in PARENTS {
        let verb_path = format!(r"{parent}\{VERB}");
        if !enabled {
            if let Some(parent_key) = RegKey::open_writable(Root::CurrentUser, parent) {
                parent_key.delete_tree(VERB);
            }
            continue;
        }
        let verb = RegKey::create(Root::CurrentUser, &verb_path)?;
        verb.set_string("MUIVerb", "What's using this?")?;
        verb.set_string("Icon", &format!("\"{exe}\",0"))?;
        let command = RegKey::create(Root::CurrentUser, &format!(r"{verb_path}\command"))?;
        command.set_string("", &format!("\"{exe}\" --unlock \"%1\""))?;
    }
    Ok(())
}
