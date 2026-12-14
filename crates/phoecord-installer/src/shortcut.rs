//! Install step: a menu shortcut that starts one Discord channel through the proxy.
//!
//! The client's own shortcut does not pass `--proxy-server`, so a proxy that runs at login is not
//! used by it. This shortcut runs `phoecord launch --channel <c>` instead (which reuses the running
//! proxy).
//!
//! * Windows: `<Start Menu>\Programs\Discord Canary (PhoeCord).lnk`, made through [`System`].
//! * Linux: `$XDG_DATA_HOME/applications/Discord Canary (PhoeCord).desktop`.
//! * macOS: `~/Applications/Discord Canary (PhoeCord).app`, a tiny bundle whose executable runs
//!   `phoecord launch --channel <c>`, so the user starts Discord through PhoeCord from Launchpad,
//!   Spotlight or the Dock without a Terminal. `LSUIElement` keeps it out of the Dock while it runs.
//!
//! The file (on macOS, the `.app` folder) is logged as a `File` step, so `uninstall` removes it like
//! any other file.

use crate::Channel;
use crate::ca::create_dir_logged;
use crate::log::{InstallLog, Step};
use crate::system::{Env, Os, System};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// What `setup` did about the shortcut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// No channel was chosen.
    NotRequested,
    /// The shortcut file now exists.
    Created { name: String, path: PathBuf },
    /// This OS has no simple shortcut; the CLI says what to run instead.
    Unsupported(Os),
}

/// `Discord Canary (PhoeCord)`.
pub fn name(channel: Channel) -> String {
    let client = match channel {
        Channel::Stable => "Discord",
        Channel::Ptb => "Discord PTB",
        Channel::Canary => "Discord Canary",
        // Its own name, so it is never taken for Discord's own Phoenix shortcut (2.2.8).
        Channel::Phoenix => "Discord Phoenix",
    };
    format!("{client} (PhoeCord)")
}

/// The arguments the shortcut passes: `launch --channel canary`.
pub fn arguments(channel: Channel) -> String {
    format!("launch --channel {}", channel.name())
}

/// Where the shortcut file goes, or `None` on an OS without one.
pub fn path(env: &Env, channel: Channel) -> Option<PathBuf> {
    let name = name(channel);
    match env.os {
        Os::Windows => Some(env.start_menu.join(format!("{name}.lnk"))),
        Os::Linux => Some(env.applications_dir.join(format!("{name}.desktop"))),
        Os::MacOs => Some(macos_bundle(env, channel)),
    }
}

/// macOS: `~/Applications/Discord Canary (PhoeCord).app`. The per-user `Applications` folder needs
/// no admin rights and still shows in Launchpad and Spotlight.
pub(crate) fn macos_bundle(env: &Env, channel: Channel) -> PathBuf {
    env.home
        .join("Applications")
        .join(format!("{}.app", name(channel)))
}

/// The `Info.plist` of the macOS launcher bundle. `LSUIElement` keeps it out of the Dock: it only
/// spawns `phoecord launch` and exits.
pub(crate) fn plist_text(channel: Channel) -> String {
    let name = name(channel);
    let id = format!("dev.phoecord.launcher.{}", channel.name());
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n\
         \t<key>CFBundleName</key>\n\t<string>{name}</string>\n\
         \t<key>CFBundleDisplayName</key>\n\t<string>{name}</string>\n\
         \t<key>CFBundleIdentifier</key>\n\t<string>{id}</string>\n\
         \t<key>CFBundleExecutable</key>\n\t<string>launch</string>\n\
         \t<key>CFBundlePackageType</key>\n\t<string>APPL</string>\n\
         \t<key>CFBundleInfoDictionaryVersion</key>\n\t<string>6.0</string>\n\
         \t<key>CFBundleShortVersionString</key>\n\t<string>1.0</string>\n\
         \t<key>LSUIElement</key>\n\t<true/>\n\
         </dict>\n</plist>\n"
    )
}

/// The executable shell script of the macOS launcher bundle: start Discord through PhoeCord with no
/// Terminal. The path to `phoecord` is single-quoted, so nothing in it is interpreted.
pub(crate) fn launcher_script(exe: &Path, channel: Channel) -> String {
    let quoted = exe.display().to_string().replace('\'', "'\\''");
    format!(
        "#!/bin/sh\nexec '{quoted}' launch --channel {}\n",
        channel.name()
    )
}

/// Build the macOS launcher `.app` at `bundle`: `Contents/Info.plist` and an executable
/// `Contents/MacOS/launch` script. Repeating setup rewrites both in place.
fn write_macos_bundle(bundle: &Path, exe: &Path, channel: Channel) -> Result<()> {
    let macos = bundle.join("Contents/MacOS");
    std::fs::create_dir_all(&macos).with_context(|| format!("creating {}", macos.display()))?;
    let plist = bundle.join("Contents/Info.plist");
    std::fs::write(&plist, plist_text(channel))
        .with_context(|| format!("writing {}", plist.display()))?;
    let script = macos.join("launch");
    std::fs::write(&script, launcher_script(exe, channel))
        .with_context(|| format!("writing {}", script.display()))?;
    make_executable(&script)
}

/// Mark `path` runnable (the launcher script). A no-op off Unix, so the Windows build and its tests
/// still compile.
#[cfg(unix)]
fn make_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path)?.permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).with_context(|| format!("chmod {}", path.display()))
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<()> {
    Ok(())
}

pub(crate) fn desktop_text(exe: &Path, channel: Channel) -> String {
    let exec = exe
        .display()
        .to_string()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    format!(
        "[Desktop Entry]\nType=Application\nName={}\n\
         Comment=Start Discord through the PhoeCord proxy\n\
         Exec=\"{exec}\" {}\nTerminal=false\nCategories=Network;InstantMessaging;\n",
        name(channel),
        arguments(channel)
    )
}

/// Create the shortcut for `channel` and log it. Safe to repeat: the file is rewritten, logged once.
pub fn install_shortcut(
    env: &Env,
    sys: &dyn System,
    log: &InstallLog,
    channel: Channel,
) -> Result<Outcome> {
    let Some(file) = path(env, channel) else {
        return Ok(Outcome::Unsupported(env.os));
    };
    let existed = file.exists();
    if let Some(dir) = file.parent() {
        create_dir_logged(log, dir)?;
    }
    match env.os {
        Os::Windows => sys.shortcut_create(
            &file,
            &env.proxy_exe,
            &arguments(channel),
            &format!("Start {} through PhoeCord", name(channel)),
        )?,
        Os::MacOs => write_macos_bundle(&file, &env.proxy_exe, channel)?,
        Os::Linux => std::fs::write(&file, desktop_text(&env.proxy_exe, channel))
            .with_context(|| format!("writing {}", file.display()))?,
    }
    if !existed {
        log.record(Step::File { path: file.clone() })?;
    }
    Ok(Outcome::Created {
        name: name(channel),
        path: file,
    })
}

/// The PowerShell that creates a `.lnk` through the WScript.Shell COM object. Every value is a
/// single-quoted PowerShell string, so nothing in a path or argument is interpreted.
pub fn lnk_script(lnk: &Path, target: &Path, args: &str, description: &str) -> String {
    let q = |s: &str| format!("'{}'", s.replace('\'', "''"));
    format!(
        "$s = (New-Object -ComObject WScript.Shell).CreateShortcut({}); \
         $s.TargetPath = {}; $s.Arguments = {}; $s.Description = {}; \
         $s.WindowStyle = 7; $s.Save()",
        q(&lnk.display().to_string()),
        q(&target.display().to_string()),
        q(args),
        q(description),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::install_with;
    use crate::system::fake::{FakeSystem, env};
    use crate::uninstall::uninstall_all;

    #[test]
    fn names_follow_the_channel() {
        assert_eq!(name(Channel::Canary), "Discord Canary (PhoeCord)");
        assert_eq!(name(Channel::Stable), "Discord (PhoeCord)");
        assert_eq!(name(Channel::Ptb), "Discord PTB (PhoeCord)");
        assert_eq!(arguments(Channel::Ptb), "launch --channel ptb");
        assert_eq!(name(Channel::Phoenix), "Discord Phoenix (PhoeCord)");
        assert_eq!(arguments(Channel::Phoenix), "launch --channel phoenix");
    }

    #[test]
    fn phoenix_gets_its_own_shortcut_and_uninstall_removes_it() {
        let t = tempfile::tempdir().unwrap();
        let e = env(Os::Windows, t.path());
        let sys = FakeSystem::default();
        let r = install_with(&e, &sys, Some(Channel::Phoenix)).unwrap();
        let lnk = e.start_menu.join("Discord Phoenix (PhoeCord).lnk");
        assert_eq!(
            r.shortcut,
            Outcome::Created {
                name: "Discord Phoenix (PhoeCord)".into(),
                path: lnk.clone()
            }
        );
        assert!(
            sys.calls().contains(&format!(
                "shortcut_create {} {} launch --channel phoenix",
                lnk.display(),
                e.proxy_exe.display()
            )),
            "{:?}",
            sys.calls()
        );
        // Discord's own shortcuts are never touched: the only one made is ours.
        let made: Vec<_> = sys
            .calls()
            .into_iter()
            .filter(|c| c.starts_with("shortcut_create"))
            .collect();
        assert_eq!(made.len(), 1);
        let u = uninstall_all(&e, &sys).unwrap();
        assert!(u.is_clean(), "{:?}", u.failed);
        assert!(!lnk.exists());
    }

    #[test]
    fn windows_asks_the_system_for_a_lnk_in_the_start_menu_and_logs_it() {
        let t = tempfile::tempdir().unwrap();
        let e = env(Os::Windows, t.path());
        let sys = FakeSystem::default();
        let r = install_with(&e, &sys, Some(Channel::Canary)).unwrap();
        let lnk = e.start_menu.join("Discord Canary (PhoeCord).lnk");
        assert_eq!(
            r.shortcut,
            Outcome::Created {
                name: "Discord Canary (PhoeCord)".into(),
                path: lnk.clone()
            }
        );
        assert!(
            sys.calls().contains(&format!(
                "shortcut_create {} {} launch --channel canary",
                lnk.display(),
                e.proxy_exe.display()
            )),
            "{:?}",
            sys.calls()
        );
        assert!(
            r.log
                .iter()
                .any(|x| x.step == Step::File { path: lnk.clone() })
        );
    }

    #[test]
    fn linux_writes_a_desktop_file_that_runs_launch() {
        let t = tempfile::tempdir().unwrap();
        let mut e = env(Os::Linux, t.path());
        e.proxy_exe = "/opt/phoecord/phoecord".into();
        let sys = FakeSystem::default();
        install_with(&e, &sys, Some(Channel::Stable)).unwrap();
        let f = e.applications_dir.join("Discord (PhoeCord).desktop");
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(text.contains("Name=Discord (PhoeCord)"), "{text}");
        assert!(
            text.contains("Exec=\"/opt/phoecord/phoecord\" launch --channel stable"),
            "{text}"
        );
        assert!(!sys.calls().iter().any(|c| c.starts_with("shortcut_create")));
    }

    #[test]
    fn macos_makes_a_launcher_bundle_that_runs_launch() {
        let t = tempfile::tempdir().unwrap();
        let mut e = env(Os::MacOs, t.path());
        e.proxy_exe = "/Applications/PhoeCord.app/Contents/MacOS/phoecord".into();
        let sys = FakeSystem::default();
        let r = install_with(&e, &sys, Some(Channel::Phoenix)).unwrap();
        let app = e.home.join("Applications/Discord Phoenix (PhoeCord).app");
        assert_eq!(
            r.shortcut,
            Outcome::Created {
                name: "Discord Phoenix (PhoeCord)".into(),
                path: app.clone()
            }
        );
        let plist = std::fs::read_to_string(app.join("Contents/Info.plist")).unwrap();
        assert!(
            plist.contains("<string>Discord Phoenix (PhoeCord)</string>"),
            "{plist}"
        );
        assert!(plist.contains("<key>LSUIElement</key>"), "{plist}");
        let script = std::fs::read_to_string(app.join("Contents/MacOS/launch")).unwrap();
        assert!(
            script.contains(
                "exec '/Applications/PhoeCord.app/Contents/MacOS/phoecord' launch --channel phoenix"
            ),
            "{script}"
        );
        // No Terminal, no Discord shortcut touched.
        assert!(!sys.calls().iter().any(|c| c.starts_with("shortcut_create")));
    }

    #[test]
    fn no_channel_means_no_shortcut() {
        let t = tempfile::tempdir().unwrap();
        let e = env(Os::Windows, t.path());
        let sys = FakeSystem::default();
        let r = install_with(&e, &sys, None).unwrap();
        assert_eq!(r.shortcut, Outcome::NotRequested);
        assert!(!sys.calls().iter().any(|c| c.starts_with("shortcut_create")));
    }

    #[test]
    fn repeating_setup_logs_the_shortcut_once() {
        let t = tempfile::tempdir().unwrap();
        let e = env(Os::Windows, t.path());
        let sys = FakeSystem::default();
        install_with(&e, &sys, Some(Channel::Canary)).unwrap();
        let again = install_with(&e, &sys, Some(Channel::Canary)).unwrap();
        assert_eq!(again.added, 0);
        let lnks = again
            .log
            .iter()
            .filter(|x| matches!(&x.step, Step::File { path } if path.extension().is_some_and(|e| e == "lnk")))
            .count();
        assert_eq!(lnks, 1);
    }

    #[test]
    fn uninstall_removes_the_shortcut_on_every_os() {
        for os in [Os::Windows, Os::Linux, Os::MacOs] {
            let t = tempfile::tempdir().unwrap();
            let e = env(os, t.path());
            let sys = FakeSystem::default();
            let r = install_with(&e, &sys, Some(Channel::Canary)).unwrap();
            let Outcome::Created { path, .. } = r.shortcut else {
                panic!("{os:?}")
            };
            // Windows/Linux write a file; macOS writes a `.app` folder.
            assert!(path.exists());
            let u = uninstall_all(&e, &sys).unwrap();
            assert!(u.is_clean(), "{os:?}: {:?}", u.failed);
            assert!(!path.exists(), "{os:?}: shortcut left");
            assert!(
                u.removed
                    .iter()
                    .any(|s| matches!(s, Step::File { path: p } if *p == path))
            );
        }
    }

    #[test]
    fn the_powershell_quotes_every_value() {
        let s = lnk_script(
            Path::new(r"C:\Users\O'Neil\Start Menu\Discord (PhoeCord).lnk"),
            Path::new(r"C:\Program Files\phoecord.exe"),
            "launch --channel canary",
            "Start $(evil) through PhoeCord",
        );
        assert!(s.contains(r"'C:\Users\O''Neil\Start Menu\Discord (PhoeCord).lnk'"));
        assert!(s.contains("$s.Arguments = 'launch --channel canary'"));
        assert!(s.contains("'Start $(evil) through PhoeCord'"));
    }
}
