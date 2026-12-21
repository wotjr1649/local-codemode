//! The environment check (S3) and the roots: `LA` and `S` come from the Known Folders only. `LOCALAPPDATA` is only
//! compared, because the plugin entry finds the executables through it; it never chooses a root.

use std::ffi::OsStr;
use std::path::Path;

use codemode_protocol::Json;
use codemode_sandbox::windows::{INSTALL_DIR_NAME, STATE_DIR_NAME, local_app_data, profile};

use super::{REFUSED, Roots, Stop, sweep};

const MISMATCH: &str = "LOCALAPPDATA differs from the Windows Known Folder LocalAppData, and the plugin finds the executables through LOCALAPPDATA; set it back to the Known Folder path, then run again";

/// The roots of the product, after the environment check.
pub fn roots() -> Result<Roots, Stop> {
    let unreadable = || Stop::new(REFUSED, "known_folder_unavailable", "");
    let la = local_app_data().ok_or_else(unreadable)?;
    check(std::env::var_os("LOCALAPPDATA").as_deref(), &la)?;
    Ok(Roots {
        la: la.join(INSTALL_DIR_NAME),
        state: profile().ok_or_else(unreadable)?.join(STATE_DIR_NAME),
    })
}

/// `LOCALAPPDATA` must name the Known Folder: both absolute, compared in full-path form without trailing separators,
/// ASCII case-insensitive. Unset or relative is a mismatch.
pub fn check(env: Option<&OsStr>, known: &Path) -> Result<(), Stop> {
    match (env.and_then(|e| normal(Path::new(e))), normal(known)) {
        (Some(a), Some(b)) if a.eq_ignore_ascii_case(&b) => Ok(()),
        _ => Err(Stop::new(REFUSED, "local_app_data_mismatch", MISMATCH)),
    }
}

fn normal(path: &Path) -> Option<String> {
    if !path.is_absolute() {
        return None;
    }
    let full = std::path::absolute(path).ok()?;
    let text = full.to_str()?;
    let text = text.strip_prefix(r"\\?\").unwrap_or(text);
    Some(text.trim_end_matches('\\').to_owned())
}

/// The `install` member of `codemode doctor --json`: the environment check as a closed item (`match`, `mismatch` or
/// `unreadable`) and the S4 counts of kept versions and leftovers (null when they cannot be read). Reads only.
pub fn doctor_json() -> Json {
    doctor_json_of(
        std::env::var_os("LOCALAPPDATA").as_deref(),
        local_app_data().as_deref(),
    )
}

/// [`doctor_json`] over the variable's value and the Known Folder.
pub fn doctor_json_of(env: Option<&OsStr>, known: Option<&Path>) -> Json {
    let number = |n: Option<u64>| n.map_or(Json::Null, |n| Json::Number(n.to_string()));
    let state = match known {
        None => "unreadable",
        Some(known) => match check(env, known) {
            Ok(()) => "match",
            Err(_) => "mismatch",
        },
    };
    let counts = known.and_then(|known| sweep::counts(&known.join(INSTALL_DIR_NAME)));
    Json::Object(vec![
        ("localAppData".to_owned(), Json::String(state.to_owned())),
        ("keptVersions".to_owned(), number(counts.map(|c| c.0))),
        ("leftovers".to_owned(), number(counts.map(|c| c.1))),
    ])
}
