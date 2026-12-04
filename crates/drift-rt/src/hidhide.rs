//! Masquage de la manette physique par HidHide (sinon le jeu voit deux manettes : double input).
//! Pilotage par IOCTL sur `\\.\HidHide` — nécessite les droits administrateur.
//! On ne retire que ce qu'on a ajouté, et l'état d'origine est écrit sur disque AVANT toute
//! modification : après un crash ou un kill, le lancement suivant répare tout seul.

use std::{ffi::c_void, fs, io, path::PathBuf, ptr};
use windows_sys::Win32::{
    Foundation::{CloseHandle, GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::{CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING},
    System::Threading::{GetCurrentProcess, QueryFullProcessImageNameW, PROCESS_NAME_NATIVE},
    System::IO::DeviceIoControl,
};

/// CTL_CODE(0x8001, f, METHOD_BUFFERED, FILE_READ_DATA), codes du driver HidHide.
const fn ctl(f: u32) -> u32 {
    (0x8001 << 16) | (1 << 14) | (f << 2)
}
const GET_WHITELIST: u32 = ctl(2048);
const SET_WHITELIST: u32 = ctl(2049);
const GET_BLACKLIST: u32 = ctl(2050);
const SET_BLACKLIST: u32 = ctl(2051);
const GET_ACTIVE: u32 = ctl(2052);
const SET_ACTIVE: u32 = ctl(2053);

/// Convertit un chemin hidapi Windows en chemin d'instance HidHide :
/// `\\?\HID#VID_054C&PID_09CC#7&2a&0&0000#{guid}` → `HID\VID_054C&PID_09CC\7&2A&0&0000`.
pub fn instance_path(hid_path: &str) -> Option<String> {
    let (inst, _guid) = hid_path.strip_prefix(r"\\?\")?.rsplit_once('#')?;
    Some(inst.replace('#', "\\").to_uppercase())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Pilote non installé.
    Missing,
    /// Installé, mais le processus n'a pas les droits administrateur.
    NeedsAdmin,
    Ready,
}

pub fn access() -> Access {
    match Ctl::open() {
        Ok(_) => Access::Ready,
        // ERROR_FILE_NOT_FOUND / ERROR_PATH_NOT_FOUND : pas de périphérique \\.\HidHide.
        Err(e) if matches!(e.raw_os_error(), Some(2 | 3)) => Access::Missing,
        Err(_) => Access::NeedsAdmin,
    }
}

/// Tant que cette valeur vit, les manettes masquées ne sont visibles que de ce programme.
#[derive(Debug)]
pub struct Hidden {
    was_active: bool,
    added_white: Option<String>,
    added_black: Vec<String>,
    /// Périphériques redémarrés au masquage (manettes Xbox), à redémarrer aussi à la restauration.
    restarted: Vec<String>,
}

impl Hidden {
    /// Whiteliste ce programme, masque `instances`, active HidHide, puis redémarre `restart`
    /// (nécessaire pour les manettes Xbox, dont les pilotes gardent la manette ouverte).
    /// Renvoie aussi un avertissement si un redémarrage a échoué (il suffit alors de rebrancher).
    pub fn hide(instances: &[String], restart: &[String]) -> io::Result<(Self, Option<String>)> {
        recover()?;
        let ctl = Ctl::open()?;
        let exe = own_image()?;
        let (mut wl, mut bl) = (ctl.get_list(GET_WHITELIST)?, ctl.get_list(GET_BLACKLIST)?);
        let has = |l: &[String], e: &str| l.iter().any(|x| x.eq_ignore_ascii_case(e));
        let mut g = Hidden {
            was_active: ctl.get_active()?,
            added_white: (!has(&wl, &exe)).then(|| exe.clone()),
            added_black: instances.iter().filter(|i| !has(&bl, i)).cloned().collect(),
            restarted: vec![],
        };
        fs::write(state_file(), g.serialize())?; // avant toute modification
        // Une erreur à partir d'ici fait tomber `g` : Drop restaure ce qui a été fait.
        if let Some(e) = &g.added_white {
            wl.push(e.clone());
            ctl.set_list(SET_WHITELIST, &wl)?;
        }
        if !g.added_black.is_empty() {
            bl.extend(g.added_black.iter().cloned());
            ctl.set_list(SET_BLACKLIST, &bl)?;
        }
        ctl.set_active(true)?;
        drop(ctl); // HidHide n'accepte qu'un seul client à la fois
        g.restarted = restart.to_vec();
        let failed = restart_devices(restart);
        let warning = (!failed.is_empty()).then(|| {
            "La manette Xbox n'a pas pu être redémarrée (droits administrateur ?) : débranche-la et rebranche-la pour qu'elle soit masquée.".to_string()
        });
        Ok((g, warning))
    }

    fn restore(&self) -> io::Result<()> {
        let ctl = Ctl::open()?;
        if let Some(e) = &self.added_white {
            let mut l = ctl.get_list(GET_WHITELIST)?;
            l.retain(|x| !x.eq_ignore_ascii_case(e));
            ctl.set_list(SET_WHITELIST, &l)?;
        }
        if !self.added_black.is_empty() {
            let mut l = ctl.get_list(GET_BLACKLIST)?;
            l.retain(|x| !self.added_black.iter().any(|e| x.eq_ignore_ascii_case(e)));
            ctl.set_list(SET_BLACKLIST, &l)?;
        }
        ctl.set_active(self.was_active)?;
        drop(ctl);
        restart_devices(&self.restarted); // pour que les jeux retrouvent la manette tout de suite
        match fs::remove_file(state_file()) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Ligne 1 : actif avant nous ; ligne 2 : exe ajouté ; lignes suivantes : manettes masquées.
    /// (Compatible avec l'ancien format à 3 lignes.)
    fn serialize(&self) -> String {
        let mut s = format!("{}\n{}\n", self.was_active as u8, self.added_white.clone().unwrap_or_default());
        for b in &self.added_black {
            s.push_str(b);
            s.push('\n');
        }
        s
    }

    fn deserialize(s: &str) -> Self {
        let mut l = s.lines();
        let was_active = l.next() == Some("1");
        let added_white = l.next().filter(|x| !x.is_empty()).map(String::from);
        let added_black = l.filter(|x| !x.is_empty()).map(String::from).collect();
        Hidden { was_active, added_white, added_black, restarted: vec![] }
    }
}

impl Drop for Hidden {
    fn drop(&mut self) {
        if let Err(e) = self.restore() {
            eprintln!(
                "⚠ Restauration HidHide échouée ({e}). Elle sera retentée au prochain lancement ; \
                 en attendant, démasque la manette dans « HidHide Configuration Client »."
            );
        }
    }
}

/// Répare l'état laissé par une session précédente interrompue.
pub fn recover() -> io::Result<()> {
    let Ok(s) = fs::read_to_string(state_file()) else { return Ok(()) };
    let g = Hidden::deserialize(&s);
    let r = g.restore();
    std::mem::forget(g); // pas de second restore via Drop
    r
}

/// Redémarre des périphériques (pnputil, Windows 10 2004+). Renvoie ceux qui ont échoué.
fn restart_devices(ids: &[String]) -> Vec<String> {
    ids.iter()
        .filter(|id| {
            !std::process::Command::new("pnputil")
                .args(["/restart-device", id.as_str()])
                .output()
                .is_ok_and(|o| o.status.success())
        })
        .cloned()
        .collect()
}

/// Ce qu'il faut masquer (et redémarrer) pour cacher cette manette aux jeux.
pub fn targets(entry: &drift_core::source::Entry) -> (Vec<String>, Vec<String>) {
    match entry.hid_path() {
        Some(p) => (hid_targets(&p), vec![]),
        None => xbox_targets(),
    }
}

/// Masquage d'une manette HID : son nœud HID, et pour une manette Bluetooth, aussi son nœud
/// Bluetooth parent (sinon certains jeux la retrouvent par ce chemin).
pub fn hid_targets(hid_path: &str) -> Vec<String> {
    let Some(inst) = instance_path(hid_path) else { return vec![] };
    let mut v = vec![inst.clone()];
    if let Some(p) = devtree::parent(&inst).filter(|p| p.starts_with("BTHENUM\\")) {
        v.push(p);
    }
    v
}

/// Manettes Xbox physiques : nœuds à masquer et nœuds à redémarrer.
/// Notre manette virtuelle (même identifiant 045E) est exclue : sa pile vient de ViGEmBus,
/// un périphérique racine (`ROOT\...`), alors qu'une vraie manette vient d'un port USB ou Bluetooth.
pub fn xbox_targets() -> (Vec<String>, Vec<String>) {
    let ms = |id: &str| id.contains("VID_045E") || id.contains("VID&0002045E");
    let (mut hide, mut restart) = (Vec::<String>::new(), Vec::<String>::new());
    for (id, class) in devtree::present() {
        let is_pad = match class.as_str() {
            "XnaComposite" | "XboxComposite" => true,
            // Collections HID des manettes XInput : marquées « IG_ » (jamais claviers ou souris).
            "HIDClass" => id.contains("IG_"),
            _ => false,
        };
        if !ms(&id) || !is_pad {
            continue;
        }
        let mut stack = vec![id.clone()];
        let mut outer = devtree::parent(&id);
        while let Some(p) = outer.clone().filter(|p| ms(p)) {
            stack.push(p.clone());
            outer = devtree::parent(&p);
        }
        if outer.as_deref().is_none_or(|o| o.starts_with("ROOT\\")) {
            continue; // manette virtuelle
        }
        let top = stack.last().unwrap().clone();
        for s in stack {
            if !hide.contains(&s) {
                hide.push(s);
            }
        }
        if !restart.contains(&top) {
            restart.push(top);
        }
    }
    (hide, restart)
}

mod devtree {
    use std::ptr;
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn string(buf: &[u16]) -> String {
        String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())]).to_uppercase()
    }

    /// Identifiant d'instance du parent.
    pub fn parent(id: &str) -> Option<String> {
        let (mut node, mut par) = (0u32, 0u32);
        let w = wide(id);
        unsafe {
            if CM_Locate_DevNodeW(&mut node, w.as_ptr(), CM_LOCATE_DEVNODE_NORMAL) != CR_SUCCESS
                || CM_Get_Parent(&mut par, node, 0) != CR_SUCCESS
            {
                return None;
            }
            let mut buf = [0u16; 512];
            (CM_Get_Device_IDW(par, buf.as_mut_ptr(), buf.len() as u32, 0) == CR_SUCCESS).then(|| string(&buf))
        }
    }

    /// (identifiant d'instance, classe) de chaque périphérique présent.
    pub fn present() -> Vec<(String, String)> {
        let mut out = vec![];
        unsafe {
            let set = SetupDiGetClassDevsW(ptr::null(), ptr::null(), ptr::null_mut(), DIGCF_ALLCLASSES | DIGCF_PRESENT);
            if set == -1isize as HDEVINFO {
                return out;
            }
            let mut i = 0;
            loop {
                let mut d: SP_DEVINFO_DATA = std::mem::zeroed();
                d.cbSize = std::mem::size_of::<SP_DEVINFO_DATA>() as u32;
                if SetupDiEnumDeviceInfo(set, i, &mut d) == 0 {
                    break;
                }
                i += 1;
                let mut id = [0u16; 512];
                if SetupDiGetDeviceInstanceIdW(set, &d, id.as_mut_ptr(), id.len() as u32, ptr::null_mut()) == 0 {
                    continue;
                }
                let mut class = [0u16; 128];
                let ok = SetupDiGetDeviceRegistryPropertyW(
                    set,
                    &d,
                    SPDRP_CLASS,
                    ptr::null_mut(),
                    class.as_mut_ptr() as *mut u8,
                    (class.len() * 2) as u32,
                    ptr::null_mut(),
                );
                let class = if ok != 0 { String::from_utf16_lossy(&class[..class.iter().position(|&c| c == 0).unwrap_or(0)]) } else { String::new() };
                out.push((string(&id), class));
            }
            SetupDiDestroyDeviceInfoList(set);
        }
        out
    }
}

fn state_file() -> PathBuf {
    std::env::temp_dir().join("joystick-drift-hidhide.txt") // nom historique : garde la réparation des anciennes sessions
}

/// Chemin de l'exe au format natif (`\Device\HarddiskVolumeN\…`), celui qu'attend la whitelist.
fn own_image() -> io::Result<String> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(GetCurrentProcess(), PROCESS_NAME_NATIVE, buf.as_mut_ptr(), &mut len) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(String::from_utf16_lossy(&buf[..len as usize]))
}

struct Ctl(HANDLE);

impl Ctl {
    fn open() -> io::Result<Self> {
        let name: Vec<u16> = "\\\\.\\HidHide\0".encode_utf16().collect();
        let h = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(Ctl(h))
    }

    fn ioctl(&self, code: u32, input: &[u8], output: &mut [u8]) -> io::Result<u32> {
        let ptr_or_null = |len: usize, p: *const u8| if len == 0 { ptr::null() } else { p };
        let mut n = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                self.0,
                code,
                ptr_or_null(input.len(), input.as_ptr()) as *const c_void,
                input.len() as u32,
                ptr_or_null(output.len(), output.as_ptr()) as *mut c_void,
                output.len() as u32,
                &mut n,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(n)
    }

    /// Listes HidHide = REG_MULTI_SZ (UTF-16, entrées séparées par \0, terminées par \0\0).
    fn get_list(&self, code: u32) -> io::Result<Vec<String>> {
        let need = self.ioctl(code, &[], &mut [])?;
        // Taille rendue en octets ou en caractères selon la version : on prend large, les \0 en trop sont ignorés.
        let mut buf = vec![0u8; need as usize * 2 + 4];
        self.ioctl(code, &[], &mut buf)?;
        let wide: Vec<u16> = buf.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        Ok(wide.split(|&c| c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect())
    }

    fn set_list(&self, code: u32, list: &[String]) -> io::Result<()> {
        let mut bytes: Vec<u8> = list
            .iter()
            .flat_map(|s| s.encode_utf16().chain([0]))
            .flat_map(u16::to_le_bytes)
            .collect();
        bytes.extend([0, 0]);
        self.ioctl(code, &bytes, &mut []).map(drop)
    }

    fn get_active(&self) -> io::Result<bool> {
        let mut b = [0u8];
        self.ioctl(GET_ACTIVE, &[], &mut b)?;
        Ok(b[0] != 0)
    }

    fn set_active(&self, on: bool) -> io::Result<()> {
        self.ioctl(SET_ACTIVE, &[on as u8], &mut []).map(drop)
    }
}

impl Drop for Ctl {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_file_formats() {
        // Jamais de Drop ici : il modifierait la vraie configuration HidHide de la machine.
        let old = Hidden::deserialize("1\nAPP.EXE\nHID/A\n"); // format v1 : une seule manette
        let (active, white, black) = (old.was_active, old.added_white.clone(), old.added_black.clone());
        std::mem::forget(old);
        assert!(active && white.is_some());
        assert_eq!(black, ["HID/A"]);

        let g = Hidden { was_active: false, added_white: None, added_black: vec!["HID/A".into(), "USB/B".into()], restarted: vec![] };
        let text = g.serialize();
        std::mem::forget(g);
        let back = Hidden::deserialize(&text);
        let black = back.added_black.clone();
        std::mem::forget(back);
        assert_eq!(black, ["HID/A", "USB/B"]);
    }

    #[test]
    fn hid_path_to_instance() {
        assert_eq!(
            instance_path(r"\\?\hid#vid_054c&pid_09cc&mi_03#7&2a5a4b3c&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}")
                .as_deref(),
            Some(r"HID\VID_054C&PID_09CC&MI_03\7&2A5A4B3C&0&0000")
        );
        assert_eq!(instance_path("pas-un-chemin"), None);
    }
}
