use std::path::Path;

use anyhow::{Result, anyhow};

#[cfg(target_os = "linux")]
use std::{env, ffi::OsStr, fs, path::PathBuf, process::Command};

#[cfg(target_os = "linux")]
use anyhow::Context;

#[cfg(target_os = "macos")]
use std::process::Command;

#[cfg(target_os = "macos")]
use anyhow::Context;

#[cfg(target_os = "windows")]
pub fn set_desktop_wallpaper(path: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SPI_SETDESKWALLPAPER, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SystemParametersInfoW,
    };

    let mut wide_path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_SETDESKWALLPAPER,
            0,
            wide_path.as_mut_ptr().cast(),
            SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
        )
    };

    if ok == 0 {
        return Err(anyhow!("Windows rejected the wallpaper change"));
    }

    Ok(())
}

#[cfg(target_os = "linux")]
pub fn set_desktop_wallpaper(path: &Path) -> Result<()> {
    let desktop = current_desktop();
    let normalized = desktop.to_ascii_lowercase();

    if normalized.contains("cosmic") {
        return set_cosmic_wallpaper(path);
    }

    if normalized.contains("gnome")
        || normalized.contains("cinnamon")
        || normalized.contains("unity")
        || normalized.contains("pantheon")
        || normalized.contains("budgie")
    {
        return set_gnome_like_wallpaper(path);
    }

    if normalized.contains("mate") {
        return set_gsettings_wallpaper(
            path,
            &[(
                "org.mate.background",
                "picture-filename",
                path.to_string_lossy().into_owned(),
            )],
        );
    }

    if normalized.contains("kde") || normalized.contains("plasma") {
        return set_kde_wallpaper(path);
    }

    if normalized.contains("xfce") {
        return set_xfce_wallpaper(path);
    }

    if normalized.contains("sway")
        || normalized.contains("hyprland")
        || env::var_os("WAYLAND_DISPLAY").is_some()
    {
        if command_exists("swww") {
            return run_command("swww", ["img".as_ref(), path.as_os_str()]);
        }
    }

    if command_exists("gsettings") {
        return set_gnome_like_wallpaper(path);
    }

    if command_exists("xwallpaper") {
        return run_command("xwallpaper", ["--zoom".as_ref(), path.as_os_str()]);
    }

    if command_exists("feh") {
        return run_command("feh", ["--bg-fill".as_ref(), path.as_os_str()]);
    }

    Err(anyhow!(
        "Could not find a supported Linux wallpaper setter for desktop '{}'. Supported paths include COSMIC via cosmic-bg config, GNOME/Cinnamon/MATE via gsettings, KDE Plasma via qdbus/qdbus6, XFCE via xfconf-query, wlroots via swww, or generic X11 via xwallpaper/feh.",
        desktop
    ))
}

#[cfg(target_os = "macos")]
pub fn set_desktop_wallpaper(path: &Path) -> Result<()> {
    let absolute = path
        .canonicalize()
        .with_context(|| format!("Could not resolve {}", path.display()))?;
    let path_text = absolute.to_string_lossy();
    let script = format!(
        r#"tell application "System Events"
  repeat with theDesktop in desktops
    set picture of theDesktop to POSIX file "{}"
  end repeat
end tell"#,
        escape_applescript_string(&path_text)
    );

    let output = Command::new("osascript")
        .args(["-e", &script])
        .output()
        .context("Could not run osascript to set the macOS wallpaper")?;

    if !output.status.success() {
        return Err(anyhow!(
            "osascript failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    Ok(())
}

#[cfg(all(
    not(target_os = "windows"),
    not(target_os = "linux"),
    not(target_os = "macos")
))]
pub fn set_desktop_wallpaper(_path: &Path) -> Result<()> {
    Err(anyhow!(
        "Setting the desktop wallpaper is only implemented for Windows, macOS, and Linux."
    ))
}

#[cfg(target_os = "macos")]
fn escape_applescript_string(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(target_os = "linux")]
fn current_desktop() -> String {
    env::var("XDG_CURRENT_DESKTOP")
        .or_else(|_| env::var("DESKTOP_SESSION"))
        .or_else(|_| env::var("GDMSESSION"))
        .unwrap_or_else(|_| "unknown".to_owned())
}

#[cfg(target_os = "linux")]
fn set_gsettings_wallpaper(path: &Path, settings: &[(&str, &str, String)]) -> Result<()> {
    if !command_exists("gsettings") {
        return Err(anyhow!(
            "gsettings is required to set the wallpaper for this desktop environment"
        ));
    }

    for (schema, key, value) in settings {
        run_command(
            "gsettings",
            [
                "set".as_ref(),
                schema.as_ref(),
                key.as_ref(),
                value.as_ref(),
            ],
        )
        .with_context(|| format!("Could not set {schema} {key} for {}", path.display()))?;
    }

    Ok(())
}

#[cfg(target_os = "linux")]
fn set_gnome_like_wallpaper(path: &Path) -> Result<()> {
    if !command_exists("gsettings") {
        return Err(anyhow!(
            "gsettings is required to set the wallpaper for this desktop environment"
        ));
    }

    let uri = path_uri(path)?;
    let schemas = [
        "org.gnome.desktop.background",
        "org.cinnamon.desktop.background",
    ];

    let mut last_error = None;
    for schema in schemas {
        match run_command(
            "gsettings",
            [
                "set".as_ref(),
                schema.as_ref(),
                "picture-uri".as_ref(),
                uri.as_ref(),
            ],
        ) {
            Ok(()) => {
                let _ = run_command(
                    "gsettings",
                    [
                        "set".as_ref(),
                        schema.as_ref(),
                        "picture-uri-dark".as_ref(),
                        uri.as_ref(),
                    ],
                );
                return Ok(());
            }
            Err(err) => last_error = Some(err),
        }
    }

    Err(last_error.unwrap_or_else(|| {
        anyhow!(
            "No supported GNOME-like gsettings wallpaper schema was available for {}",
            path.display()
        )
    }))
}

#[cfg(target_os = "linux")]
fn set_cosmic_wallpaper(path: &Path) -> Result<()> {
    let config_dir = cosmic_background_config_dir()?;
    fs::create_dir_all(&config_dir)
        .with_context(|| format!("Could not create {}", config_dir.display()))?;

    let absolute = absolute_path(path)?;
    let entry = format!(
        r#"( output: "all", source: Path("{}"), filter_by_theme: false, rotation_frequency: 3600, filter_method: Lanczos, scaling_mode: Zoom, sampling_method: Alphanumeric, )
"#,
        escape_ron_string(&absolute.to_string_lossy())
    );

    let all_path = config_dir.join("all");
    fs::write(&all_path, entry)
        .with_context(|| format!("Could not write {}", all_path.display()))?;

    let same_on_all_path = config_dir.join("same-on-all");
    fs::write(&same_on_all_path, "true\n")
        .with_context(|| format!("Could not write {}", same_on_all_path.display()))?;

    Ok(())
}

#[cfg(target_os = "linux")]
fn set_kde_wallpaper(path: &Path) -> Result<()> {
    let qdbus = if command_exists("qdbus6") {
        "qdbus6"
    } else if command_exists("qdbus") {
        "qdbus"
    } else {
        return Err(anyhow!(
            "qdbus6 or qdbus is required to set the wallpaper on KDE Plasma"
        ));
    };

    let uri = path_uri(path)?;
    let script = format!(
        r#"const wallpaper = "{}";
for (const desktop of desktops()) {{
  desktop.wallpaperPlugin = "org.kde.image";
  desktop.currentConfigGroup = ["Wallpaper", "org.kde.image", "General"];
  desktop.writeConfig("Image", wallpaper);
  desktop.reloadConfig();
}}"#,
        escape_js_string(&uri)
    );

    run_command(
        qdbus,
        [
            "org.kde.plasmashell".as_ref(),
            "/PlasmaShell".as_ref(),
            "org.kde.PlasmaShell.evaluateScript".as_ref(),
            script.as_ref(),
        ],
    )
}

#[cfg(target_os = "linux")]
fn set_xfce_wallpaper(path: &Path) -> Result<()> {
    if !command_exists("xfconf-query") {
        return Err(anyhow!(
            "xfconf-query is required to set the wallpaper on XFCE"
        ));
    }

    let output = Command::new("xfconf-query")
        .args(["-c", "xfce4-desktop", "-l"])
        .output()
        .context("Could not list XFCE desktop properties")?;

    if !output.status.success() {
        return Err(anyhow!(
            "xfconf-query could not list XFCE desktop properties: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    let properties = String::from_utf8_lossy(&output.stdout);
    let mut set_any = false;
    for property in properties
        .lines()
        .filter(|line| line.ends_with("/last-image"))
    {
        run_command(
            "xfconf-query",
            [
                "-c".as_ref(),
                "xfce4-desktop".as_ref(),
                "-p".as_ref(),
                property.as_ref(),
                "-s".as_ref(),
                path.as_os_str(),
            ],
        )?;
        set_any = true;
    }

    if set_any {
        Ok(())
    } else {
        run_command(
            "xfconf-query",
            [
                "-c".as_ref(),
                "xfce4-desktop".as_ref(),
                "-p".as_ref(),
                "/backdrop/screen0/monitor0/workspace0/last-image".as_ref(),
                "-s".as_ref(),
                path.as_os_str(),
            ],
        )
    }
}

#[cfg(target_os = "linux")]
fn path_uri(path: &Path) -> Result<String> {
    let absolute = absolute_path(path)?;
    let path_text = absolute.to_string_lossy().replace('\\', "/");
    Ok(format!("file://{}", percent_encode_path(&path_text)))
}

#[cfg(target_os = "linux")]
fn absolute_path(path: &Path) -> Result<PathBuf> {
    if let Ok(absolute) = path.canonicalize() {
        return Ok(absolute);
    }

    if path.is_absolute() {
        return Ok(PathBuf::from(path));
    }

    Ok(env::current_dir()
        .context("Could not determine the current directory")?
        .join(path))
}

#[cfg(target_os = "linux")]
fn cosmic_background_config_dir() -> Result<PathBuf> {
    if let Some(config_home) = env::var_os("XDG_CONFIG_HOME") {
        return Ok(PathBuf::from(config_home)
            .join("cosmic")
            .join("com.system76.CosmicBackground")
            .join("v1"));
    }

    let home = env::var_os("HOME").ok_or_else(|| {
        anyhow!("HOME or XDG_CONFIG_HOME is required to set the wallpaper on COSMIC")
    })?;
    Ok(PathBuf::from(home)
        .join(".config")
        .join("cosmic")
        .join("com.system76.CosmicBackground")
        .join("v1"))
}

#[cfg(target_os = "linux")]
fn percent_encode_path(path: &str) -> String {
    path.bytes()
        .flat_map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                vec![byte as char]
            }
            _ => format!("%{byte:02X}").chars().collect(),
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn escape_js_string(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(target_os = "linux")]
fn escape_ron_string(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(target_os = "linux")]
fn command_exists(command: &str) -> bool {
    let Some(paths) = env::var_os("PATH") else {
        return false;
    };

    env::split_paths(&paths).any(|dir| dir.join(command).is_file())
}

#[cfg(target_os = "linux")]
fn run_command<const N: usize>(program: &str, args: [&OsStr; N]) -> Result<()> {
    let output = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("Could not run {program}"))?;

    if !output.status.success() {
        return Err(anyhow!(
            "{} failed: {}",
            program,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    Ok(())
}
