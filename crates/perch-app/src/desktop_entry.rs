//! `perch --install-desktop [data-dir]`
//!
//! Gives Perch an icon and a launcher entry on Linux: writes the icon this
//! binary carries into the hicolor theme and a `perch.desktop` whose Exec is
//! this binary, under `data-dir`, or `$XDG_DATA_HOME`, or `~/.local/share`.
//! A launcher and a Wayland compositor find an app's icon only through
//! those files, never inside the binary, so the install scripts run this.
//! Run it again to point the entry at a moved binary.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Desktop entry / window application ID on Linux (Wayland `app_id`, X11
/// `WM_CLASS`, and `StartupWMClass` in `perch.desktop`).
pub const APP_ID: &str = "perch";

const ICON: &[u8] = include_bytes!("../../../assets/perch.svg");

pub fn run(args: &[String]) {
    if !cfg!(target_os = "linux") {
        eprintln!("perch --install-desktop is for Linux; a Mac gets Perch.app");
        std::process::exit(2);
    }
    let Some(data_dir) = resolve_data_dir(args) else {
        eprintln!("usage: perch --install-desktop [data-dir]");
        std::process::exit(2);
    };
    if let Err(error) = install(&data_dir) {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}

fn resolve_data_dir(args: &[String]) -> Option<PathBuf> {
    match args {
        [] => default_data_dir(),
        [dir] if !dir.is_empty() && !dir.starts_with('-') => Some(PathBuf::from(dir)),
        _ => None,
    }
}

fn default_data_dir() -> Option<PathBuf> {
    // The spec says to ignore a relative XDG_DATA_HOME.
    let xdg = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute());
    xdg.or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share")))
}

fn install(data_dir: &Path) -> Result<(), String> {
    // Resolved, so the entry names the binary itself and not a symlink to
    // it that may later point elsewhere.
    let exe =
        std::env::current_exe().map_err(|error| format!("can't find this binary: {error}"))?;
    let exe = exe.to_str().ok_or_else(|| {
        format!(
            "{} is not UTF-8, which a launcher entry needs",
            exe.display()
        )
    })?;
    let exec = exec_value(exe)
        .ok_or_else(|| format!("{exe:?} has a line break, which a launcher entry can't hold"))?;

    let hicolor = data_dir.join("icons/hicolor");
    let icon = hicolor.join("scalable/apps/perch.svg");
    let applications = data_dir.join("applications");
    let entry = applications.join("perch.desktop");
    write(&icon, ICON)?;
    write(&entry, desktop_entry(&exec).as_bytes())?;

    // Refresh the launcher's caches where the tools exist; most launchers
    // also notice the new files on their own. The icon cache is only
    // refreshed, never created: a new one would hide icons other apps
    // install here later.
    quietly("update-desktop-database", &[applications.as_os_str()]);
    if hicolor.join("icon-theme.cache").is_file() {
        quietly(
            "gtk-update-icon-cache",
            &["-q".as_ref(), "-t".as_ref(), hicolor.as_os_str()],
        );
    }

    println!("Installed {} and {}", icon.display(), entry.display());
    Ok(())
}

/// Writes beside the file, then renames over it, so a launcher reading the
/// old one never sees half of the new.
fn write(path: &Path, contents: &[u8]) -> Result<(), String> {
    let dir = path.parent().expect("an install path has a parent");
    std::fs::create_dir_all(dir)
        .map_err(|error| format!("can't create {}: {error}", dir.display()))?;
    let name = path.file_name().expect("an install path has a name");
    let temp = dir.join(format!(".{}.new", name.to_string_lossy()));
    std::fs::write(&temp, contents)
        .and_then(|()| std::fs::rename(&temp, path))
        .map_err(|error| format!("can't write {}: {error}", path.display()))
}

fn quietly(program: &str, args: &[&std::ffi::OsStr]) {
    let _ = Command::new(program)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn desktop_entry(exec: &str) -> String {
    // StartupWMClass matches the Wayland app_id and X11 WM_CLASS set on the
    // window via WindowConfig::app_id, which is how Linux compositors and
    // window managers tie the window to this entry and its icon.
    format!(
        "[Desktop Entry]
Type=Application
Name=Perch
Comment=Review pull requests
Exec={exec}
Icon=perch
Terminal=false
Categories=Development;
StartupWMClass={APP_ID}
"
    )
}

/// The Exec value that runs `path`, per the Desktop Entry spec: quoted when
/// it holds a reserved character, with `"`, `` ` ``, `$` and `\` escaped
/// inside the quotes, then `\` escaped again as a string value and `%`
/// doubled so it is no field code. None for a path with a line break.
fn exec_value(path: &str) -> Option<String> {
    if path.contains(['\n', '\r']) {
        return None;
    }
    const RESERVED: &[char] = &[
        ' ', '\t', '"', '\'', '\\', '>', '<', '~', '|', '&', ';', '$', '*', '?', '#', '(', ')', '`',
    ];
    let arg = if path.contains(RESERVED) {
        let mut quoted = String::from("\"");
        for c in path.chars() {
            if matches!(c, '"' | '`' | '$' | '\\') {
                quoted.push('\\');
            }
            quoted.push(c);
        }
        quoted.push('"');
        quoted
    } else {
        path.to_string()
    };
    Some(arg.replace('\\', "\\\\").replace('%', "%%"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_path_is_left_bare() {
        assert_eq!(
            exec_value("/home/me/.local/bin/perch").as_deref(),
            Some("/home/me/.local/bin/perch")
        );
    }

    #[test]
    fn a_path_with_a_space_is_quoted() {
        assert_eq!(
            exec_value("/home/me/My Apps/perch").as_deref(),
            Some("\"/home/me/My Apps/perch\"")
        );
    }

    #[test]
    fn quote_dollar_and_backslash_are_escaped_twice_over() {
        // `\` is escaped inside the quotes, then that escape and the
        // original are each escaped again as a string value.
        assert_eq!(
            exec_value("/a\"b$c\\d").as_deref(),
            Some("\"/a\\\\\"b\\\\$c\\\\\\\\d\"")
        );
    }

    #[test]
    fn a_percent_is_not_a_field_code() {
        assert_eq!(
            exec_value("/opt/100%/perch").as_deref(),
            Some("/opt/100%%/perch")
        );
    }

    #[test]
    fn a_line_break_is_refused() {
        assert_eq!(exec_value("/a\nb/perch"), None);
    }

    #[test]
    fn the_bundled_icon_is_an_svg() {
        assert!(std::str::from_utf8(ICON).unwrap().contains("<svg"));
    }

    #[test]
    fn resolve_data_dir_rejects_empty_and_flag_like_arguments() {
        assert_eq!(
            resolve_data_dir(&["/opt/share".into()]),
            Some(PathBuf::from("/opt/share"))
        );
        assert_eq!(resolve_data_dir(&["".into()]), None);
        assert_eq!(resolve_data_dir(&["--help".into()]), None);
        assert_eq!(resolve_data_dir(&["-h".into()]), None);
        assert_eq!(resolve_data_dir(&["/a".into(), "/b".into()]), None);
    }

    #[test]
    fn install_writes_the_icon_and_an_entry_for_this_binary() {
        let dir = tempfile::tempdir().unwrap();
        install(dir.path()).unwrap();

        let icon = std::fs::read(dir.path().join("icons/hicolor/scalable/apps/perch.svg")).unwrap();
        assert_eq!(icon, ICON);
        let entry = std::fs::read_to_string(dir.path().join("applications/perch.desktop")).unwrap();
        let exe = std::env::current_exe().unwrap();
        let exec = exec_value(exe.to_str().unwrap()).unwrap();
        assert!(entry.contains(&format!("\nExec={exec}\n")), "{entry}");
        assert!(entry.contains("\nIcon=perch\n"));
        // No temp files left behind.
        assert!(!dir.path().join("applications/.perch.desktop.new").exists());
    }
}
