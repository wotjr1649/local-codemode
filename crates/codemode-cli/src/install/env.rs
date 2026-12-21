//! The environment check (S3) and the roots: `LA` and `S` come from the Known Folders only. `LOCALAPPDATA` is only
//! compared, because the plugin entry finds the executables through it; it never chooses a root.

use std::ffi::OsStr;
use std::path::Path;

use codemode_protocol::Json;
use codemode_sandbox::windows::{
    INSTALL_DIR_NAME, Placement, STATE_DIR_NAME, is_version, local_app_data, placement_of, profile,
};

use super::{REFUSED, Roots, Stop, files, sweep};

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
/// `unreadable`) and the S4 counts of kept versions and leftovers (null when they cannot be read, or when this image
/// is not the installed one). Reads only.
pub fn doctor_json() -> Json {
    let image = std::env::current_exe()
        .ok()
        .and_then(|exe| files::canonical(exe.parent()?));
    doctor_json_of(
        std::env::var_os("LOCALAPPDATA").as_deref(),
        local_app_data().as_deref(),
        image.as_deref(),
        sweep::counts,
    )
}

/// [`doctor_json`] over the variable's value, the Known Folder, the canonical image directory and the inventory.
pub fn doctor_json_of(
    env: Option<&OsStr>,
    known: Option<&Path>,
    image: Option<&Path>,
    counts: impl FnOnce(&Path) -> Option<(u64, u64)>,
) -> Json {
    let number = |n: Option<u64>| n.map_or(Json::Null, |n| Json::Number(n.to_string()));
    let state = match known {
        None => "unreadable",
        Some(known) => match check(env, known) {
            Ok(()) => "match",
            Err(_) => "mismatch",
        },
    };
    // Only an image directly in LA\bin\<V> reads the install's inventory. The shape is checked on the path alone first,
    // so a disposable or test copy never touches the real install, not even to canonicalize it.
    let la = known
        .filter(|_| image.is_some_and(installed_shape))
        .and_then(|known| files::canonical(&known.join(INSTALL_DIR_NAME)));
    let installed = image
        .zip(la.as_deref())
        .is_some_and(|(image, la)| matches!(placement_of(image, Some(la)), Placement::Installed));
    let counts = la.filter(|_| installed).and_then(|la| counts(&la));
    Json::Object(vec![
        ("localAppData".to_owned(), Json::String(state.to_owned())),
        ("keptVersions".to_owned(), number(counts.map(|c| c.0))),
        ("leftovers".to_owned(), number(counts.map(|c| c.1))),
    ])
}

/// True for a directory path shaped `...\local-codemode\bin\<V>` (ASCII case-insensitive), judged on the path alone.
fn installed_shape(image: &Path) -> bool {
    fn leaf(p: Option<&Path>) -> Option<&str> {
        p.and_then(Path::file_name).and_then(OsStr::to_str)
    }
    let bin = image.parent();
    leaf(Some(image)).is_some_and(is_version)
        && leaf(bin).is_some_and(|n| n.eq_ignore_ascii_case("bin"))
        && leaf(bin.and_then(Path::parent))
            .is_some_and(|n| n.eq_ignore_ascii_case(INSTALL_DIR_NAME))
}

#[cfg(test)]
mod shape_tests {
    use super::*;

    #[test]
    fn only_an_installed_shape_may_touch_the_install() {
        for (path, want) in [
            (r"C:\u\AppData\Local\local-codemode\bin\0.3.0", true),
            (r"C:\u\AppData\Local\LOCAL-CODEMODE\BIN\10.2.3", true),
            (r"C:\t\root\bin", false),
            (r"C:\u\AppData\Local\local-codemode\bin", false),
            (
                r"C:\u\AppData\Local\local-codemode\staging\0.3.0\bin",
                false,
            ),
            (
                r"C:\u\AppData\Local\local-codemode\staging\hook-ab12",
                false,
            ),
            (r"C:\t\other\bin\0.3.0", false),
            (r"C:\u\AppData\Local\local-codemode\bin\current", false),
            (r"0.3.0", false),
        ] {
            assert_eq!(installed_shape(Path::new(path)), want, "{path}");
        }
        // A known folder that names a directory which does not exist proves nothing; the shape gate is what keeps a
        // disposable image away from it, so an absent image or a test-root image yields null counts.
        let absent = Path::new(r"C:\definitely-absent-known-folder");
        let json = |image: Option<&Path>| {
            doctor_json_of(None, Some(absent), image, |_| panic!("inventory read"))
        };
        assert!(matches!(json(None), Json::Object(_)));
        assert!(matches!(
            json(Some(Path::new(r"C:\t\root\bin"))),
            Json::Object(_)
        ));
    }
}
