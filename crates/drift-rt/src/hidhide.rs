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

/// Tant que cette valeur vit, la manette est masquée pour tous les programmes sauf celui-ci.
#[derive(Debug)]
pub struct Hidden {
    was_active: bool,
    added_white: Option<String>,
    added_black: Option<String>,
}

impl Hidden {
    /// Whiteliste ce programme, masque `instance` et active HidHide.
    pub fn hide(instance: &str) -> io::Result<Self> {
        recover()?;
        let ctl = Ctl::open()?;
        let exe = own_image()?;
        let (mut wl, mut bl) = (ctl.get_list(GET_WHITELIST)?, ctl.get_list(GET_BLACKLIST)?);
        let missing = |l: &[String], e: &str| (!l.iter().any(|x| x.eq_ignore_ascii_case(e))).then(|| e.to_string());
        let g = Hidden {
            was_active: ctl.get_active()?,
            added_white: missing(&wl, &exe),
            added_black: missing(&bl, instance),
        };
        fs::write(state_file(), g.serialize())?; // avant toute modification
        // Une erreur à partir d'ici fait tomber `g` : Drop restaure ce qui a été fait.
        if let Some(e) = &g.added_white {
            wl.push(e.clone());
            ctl.set_list(SET_WHITELIST, &wl)?;
        }
        if let Some(e) = &g.added_black {
            bl.push(e.clone());
            ctl.set_list(SET_BLACKLIST, &bl)?;
        }
        ctl.set_active(true)?;
        Ok(g)
    }

    fn restore(&self) -> io::Result<()> {
        let ctl = Ctl::open()?;
        for (get, set, added) in [
            (GET_WHITELIST, SET_WHITELIST, &self.added_white),
            (GET_BLACKLIST, SET_BLACKLIST, &self.added_black),
        ] {
            if let Some(e) = added {
                let mut l = ctl.get_list(get)?;
                l.retain(|x| !x.eq_ignore_ascii_case(e));
                ctl.set_list(set, &l)?;
            }
        }
        ctl.set_active(self.was_active)?;
        match fs::remove_file(state_file()) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    fn serialize(&self) -> String {
        let o = |s: &Option<String>| s.clone().unwrap_or_default();
        format!("{}\n{}\n{}\n", self.was_active as u8, o(&self.added_white), o(&self.added_black))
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
    let mut l = s.lines();
    let mut next = || l.next().filter(|x| !x.is_empty()).map(String::from);
    let g = Hidden { was_active: next().as_deref() == Some("1"), added_white: next(), added_black: next() };
    let r = g.restore();
    std::mem::forget(g); // pas de second restore via Drop
    r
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
    fn hid_path_to_instance() {
        assert_eq!(
            instance_path(r"\\?\hid#vid_054c&pid_09cc&mi_03#7&2a5a4b3c&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}")
                .as_deref(),
            Some(r"HID\VID_054C&PID_09CC&MI_03\7&2A5A4B3C&0&0000")
        );
        assert_eq!(instance_path("pas-un-chemin"), None);
    }
}
