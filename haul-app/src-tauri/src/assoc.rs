//! Opening .torrent files and magnet links from Windows (Explorer, a browser) with Haul.
//!
//! Everything goes under the user's own registry (HKCU, no admin). Haul never takes either over
//! from another app: it becomes the default only when nothing else is, and otherwise just shows up
//! in "Open with" and in Windows' Default apps, where the user can pick it.

use serde::Serialize;

#[derive(Serialize, Clone, Debug, Default)]
pub struct Status {
    /// double-clicking a .torrent file opens Haul
    pub torrent: bool,
    /// clicking a magnet link opens Haul
    pub magnet: bool,
}

/// Where the keys go. Real use writes the user's file types; the self-test writes a scratch tree.
pub struct Paths {
    pub classes: String,
    pub app: String,
    pub registered: String,
}

impl Paths {
    pub fn user() -> Self {
        Paths {
            classes: r"Software\Classes".into(),
            app: r"Software\Haul\Capabilities".into(),
            registered: r"Software\RegisteredApplications".into(),
        }
    }
}

const TORRENT_ID: &str = "Haul.Torrent";
const MAGNET_ID: &str = "Haul.Magnet";

#[cfg(windows)]
mod imp {
    use super::*;
    use anyhow::Result;
    use std::path::Path;
    use winreg::{enums::*, RegKey};

    fn hkcu() -> RegKey {
        RegKey::predef(HKEY_CURRENT_USER)
    }

    fn open_command(exe: &Path) -> String {
        format!("\"{}\" \"%1\"", exe.display())
    }

    /// The command Windows runs today for this file type or link scheme, as the user sees it
    /// (their own keys first, then the machine's).
    fn current_command(classes: &str, class: &str) -> Option<String> {
        let read = |root: &RegKey, base: &str| -> Option<String> {
            let k = root.open_subkey(format!(r"{base}\{class}\shell\open\command")).ok()?;
            k.get_value::<String, _>("").ok().filter(|v| !v.trim().is_empty())
        };
        read(&hkcu(), classes).or_else(|| read(&RegKey::predef(HKEY_LOCAL_MACHINE), r"Software\Classes"))
    }

    fn progid_of_ext(classes: &str, ext: &str) -> Option<String> {
        let read = |root: &RegKey, base: &str| -> Option<String> {
            root.open_subkey(format!(r"{base}\{ext}")).ok()?.get_value::<String, _>("").ok().filter(|v| !v.trim().is_empty())
        };
        read(&hkcu(), classes).or_else(|| read(&RegKey::predef(HKEY_LOCAL_MACHINE), r"Software\Classes"))
    }

    /// Another program, not Haul, opens this today.
    fn someone_else(cmd: Option<String>, exe: &Path) -> bool {
        match cmd {
            None => false,
            Some(c) => {
                let c = c.to_ascii_lowercase();
                !(c.contains(&exe.display().to_string().to_ascii_lowercase()) || c.contains("haul.exe"))
            }
        }
    }

    pub fn register(p: &Paths, exe: &Path) -> Result<Status> {
        let cu = hkcu();
        let cmd = open_command(exe);
        let icon = format!("\"{}\",0", exe.display());

        // our own classes, always kept pointing at this copy of Haul
        let (t, _) = cu.create_subkey(format!(r"{}\{TORRENT_ID}", p.classes))?;
        t.set_value("", &"Torrent file")?;
        t.create_subkey("DefaultIcon")?.0.set_value("", &icon)?;
        t.create_subkey(r"shell\open\command")?.0.set_value("", &cmd)?;
        let (m, _) = cu.create_subkey(format!(r"{}\{MAGNET_ID}", p.classes))?;
        m.set_value("", &"Magnet link")?;
        m.set_value("URL Protocol", &"")?;
        m.create_subkey("DefaultIcon")?.0.set_value("", &icon)?;
        m.create_subkey(r"shell\open\command")?.0.set_value("", &cmd)?;

        // "Open with" for .torrent, and Haul listed in Default apps for both
        cu.create_subkey(format!(r"{}\.torrent\OpenWithProgids", p.classes))?.0.set_value(TORRENT_ID, &"")?;
        let (caps, _) = cu.create_subkey(&p.app)?;
        caps.set_value("ApplicationName", &"Haul")?;
        caps.set_value("ApplicationDescription", &"Download anything from anywhere")?;
        caps.create_subkey("FileAssociations")?.0.set_value(".torrent", &TORRENT_ID)?;
        caps.create_subkey("URLAssociations")?.0.set_value("magnet", &MAGNET_ID)?;
        cu.create_subkey(&p.registered)?.0.set_value("Haul", &p.app)?;

        // the default, only where nobody else has it
        let torrent_owner = progid_of_ext(&p.classes, ".torrent").filter(|id| id != TORRENT_ID);
        let torrent_taken = torrent_owner.is_some_and(|id| someone_else(current_command(&p.classes, &id), exe));
        if !torrent_taken {
            cu.create_subkey(format!(r"{}\.torrent", p.classes))?.0.set_value("", &TORRENT_ID)?;
        }
        if !someone_else(current_command(&p.classes, "magnet"), exe) {
            let (k, _) = cu.create_subkey(format!(r"{}\magnet", p.classes))?;
            k.set_value("", &"URL:Magnet link")?;
            k.set_value("URL Protocol", &"")?;
            k.create_subkey("DefaultIcon")?.0.set_value("", &icon)?;
            k.create_subkey(r"shell\open\command")?.0.set_value("", &cmd)?;
        }
        Ok(status(p, exe))
    }

    pub fn status(p: &Paths, exe: &Path) -> Status {
        let torrent = progid_of_ext(&p.classes, ".torrent")
            .and_then(|id| current_command(&p.classes, &id))
            .is_some_and(|c| !someone_else(Some(c), exe));
        let magnet = current_command(&p.classes, "magnet").is_some_and(|c| !someone_else(Some(c), exe));
        // a choice made in Windows' own "Always use this app" wins over the keys above
        let chosen = |sub: &str| -> Option<String> {
            hkcu().open_subkey(sub).ok()?.get_value::<String, _>("ProgId").ok()
        };
        let torrent_choice = chosen(r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.torrent\UserChoice");
        let magnet_choice = chosen(r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\magnet\UserChoice");
        Status {
            torrent: match torrent_choice { Some(id) => id == TORRENT_ID, None => torrent },
            magnet: match magnet_choice { Some(id) => id == MAGNET_ID, None => magnet },
        }
    }

    /// Take Haul out again, leaving whatever other apps set alone.
    pub fn unregister(p: &Paths, exe: &Path) -> Result<()> {
        let cu = hkcu();
        if let Ok(k) = cu.open_subkey_with_flags(format!(r"{}\.torrent", p.classes), KEY_ALL_ACCESS) {
            if k.get_value::<String, _>("").ok().as_deref() == Some(TORRENT_ID) {
                let _ = k.delete_value("");
            }
        }
        if let Ok(k) = cu.open_subkey_with_flags(format!(r"{}\.torrent\OpenWithProgids", p.classes), KEY_ALL_ACCESS) {
            let _ = k.delete_value(TORRENT_ID);
        }
        if !someone_else(current_command(&p.classes, "magnet"), exe) && current_command(&p.classes, "magnet").is_some() {
            let _ = cu.delete_subkey_all(format!(r"{}\magnet", p.classes));
        }
        let _ = cu.delete_subkey_all(format!(r"{}\{TORRENT_ID}", p.classes));
        let _ = cu.delete_subkey_all(format!(r"{}\{MAGNET_ID}", p.classes));
        let _ = cu.delete_subkey_all(&p.app);
        if let Ok(k) = cu.open_subkey_with_flags(&p.registered, KEY_ALL_ACCESS) {
            let _ = k.delete_value("Haul");
        }
        Ok(())
    }
}

#[cfg(windows)]
pub use imp::{register, status, unregister};

#[cfg(not(windows))]
mod imp {
    use super::*;
    pub fn register(_: &Paths, _: &std::path::Path) -> anyhow::Result<Status> { Ok(Status::default()) }
    pub fn status(_: &Paths, _: &std::path::Path) -> Status { Status::default() }
    pub fn unregister(_: &Paths, _: &std::path::Path) -> anyhow::Result<()> { Ok(()) }
}
#[cfg(not(windows))]
pub use imp::{register, status, unregister};
