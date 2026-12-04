//! Sources d'entrée : une seule interface pour toutes les manettes.
//! - PlayStation et Nintendo : reports HID connus (device.rs), avec toutes leurs fonctions.
//! - Xbox et compatibles XInput : API XInput, interrogée en continu.
//! - Toute autre manette HID : axes et boutons lus via le descripteur HID de Windows.
//! Les sticks sont rendus en `[u16; 4]` ; XInput et HID générique sont ramenés sur 16 bits.

use crate::device::Model;
use hidapi::{BusType, DeviceInfo, HidApi, HidDevice};
use std::io;
use std::time::{Duration, Instant};

/// Un état de manette.
#[derive(Clone, Copy, Debug, Default)]
pub struct Frame {
    /// [lx, ly, rx, ry] en unités brutes du modèle.
    pub raw: [u16; 4],
    /// Boutons au format XInput.
    pub buttons: u16,
    pub lt: u8,
    pub rt: u8,
}

/// Une manette branchée.
#[derive(Clone, Debug)]
pub struct Entry {
    pub model: Model,
    pub name: String,
    pub kind: Kind,
}

#[derive(Clone, Debug)]
pub enum Kind {
    Hid(DeviceInfo),
    /// Indice joueur XInput (0 à 3) au moment de la détection.
    XInput(u32),
}

/// Constructeur des manettes Xbox : lues via XInput, jamais via HID (sinon doublons).
const MICROSOFT: u16 = 0x045E;

/// Toutes les manettes branchées, des plus complètement prises en charge aux génériques.
pub fn list(api: &HidApi) -> Vec<Entry> {
    let mut out: Vec<Entry> = vec![];
    let mut seen = std::collections::HashSet::new();
    for d in api.device_list() {
        if !seen.insert(d.path().to_owned()) {
            continue;
        }
        let model = match Model::from_ids(d.vendor_id(), d.product_id()) {
            Some(m) => m,
            // Page « Generic Desktop », usage Joystick (4) ou Gamepad (5).
            // Lecture générique via le parseur HID de Windows : pas d'équivalent ailleurs pour l'instant.
            None if cfg!(windows) && d.vendor_id() != MICROSOFT && d.usage_page() == 1 && matches!(d.usage(), 4 | 5) => Model::Generic,
            None => continue,
        };
        let name = match (model, d.product_string()) {
            (Model::Generic, Some(p)) if !p.trim().is_empty() => p.trim().to_string(),
            (Model::Generic, _) => format!("Manette {:04X}:{:04X}", d.vendor_id(), d.product_id()),
            (_, p) => p.unwrap_or("Manette").to_string(),
        };
        out.push(Entry { model, name, kind: Kind::Hid(d.clone()) });
    }
    for i in 0..4 {
        if xinput::state(i).is_some() {
            out.push(Entry { model: Model::Xbox, name: format!("XInput · joueur {}", i + 1), kind: Kind::XInput(i) });
        }
    }
    out
}

impl Entry {
    pub fn open(&self, api: &HidApi) -> io::Result<Source> {
        match &self.kind {
            Kind::XInput(i) => Ok(Source::XInput(xinput::Reader::new(*i))),
            Kind::Hid(info) => {
                let dev = info.open_device(api).map_err(io::Error::other)?;
                if self.model == Model::Generic {
                    let parser = generic::Parser::new(&info.path().to_string_lossy())?;
                    return Ok(Source::Generic { dev, parser, buf: vec![0; 512] });
                }
                self.model.init(&dev).map_err(io::Error::other)?;
                Ok(Source::Hid { dev, model: self.model })
            }
        }
    }

    /// Identifiant stable pour retrouver la calibration enregistrée.
    pub fn profile_key(&self) -> String {
        match &self.kind {
            // Les indices XInput changent d'une session à l'autre.
            Kind::XInput(_) => "Xbox".into(),
            Kind::Hid(d) if self.model == Model::Generic => {
                format!("Generic-{:04x}{:04x}-{}", d.vendor_id(), d.product_id(), d.serial_number().unwrap_or(""))
            }
            // Format de la v1 : les calibrations déjà enregistrées restent valables.
            Kind::Hid(d) => format!("{:?}-{}", self.model, d.serial_number().unwrap_or("")),
        }
    }

    pub fn hid_path(&self) -> Option<String> {
        match &self.kind {
            Kind::Hid(d) => Some(d.path().to_string_lossy().into_owned()),
            Kind::XInput(_) => None,
        }
    }

    /// « Filaire (USB) », « Sans fil (Bluetooth) »… ou None si inconnu.
    pub fn connection(&self) -> Option<&'static str> {
        match &self.kind {
            // L'adaptateur sans fil Sony se présente comme une manette USB.
            Kind::Hid(d) if d.vendor_id() == 0x054C && d.product_id() == 0x0BA0 => Some("Sans fil (adaptateur)"),
            Kind::Hid(d) => match d.bus_type() {
                BusType::Usb => Some("Filaire (USB)"),
                BusType::Bluetooth => Some("Sans fil (Bluetooth)"),
                _ => None,
            },
            Kind::XInput(i) => xinput::wired(*i).map(|w| if w { "Filaire" } else { "Sans fil" }),
        }
    }

    pub fn is_usb(&self) -> bool {
        matches!(&self.kind, Kind::Hid(d) if matches!(d.bus_type(), BusType::Usb))
    }

    /// DualSense Edge : profils et calibration propres, non pris en charge pour l'écriture.
    pub fn is_dualsense_edge(&self) -> bool {
        matches!(&self.kind, Kind::Hid(d) if d.product_id() == 0x0DF2 && d.vendor_id() == 0x054C)
    }
}

pub enum Source {
    Hid { dev: HidDevice, model: Model },
    Generic { dev: HidDevice, parser: generic::Parser, buf: Vec<u8> },
    XInput(xinput::Reader),
}

impl Source {
    pub fn model(&self) -> Model {
        match self {
            Source::Hid { model, .. } => *model,
            Source::Generic { .. } => Model::Generic,
            Source::XInput(_) => Model::Xbox,
        }
    }

    /// Le périphérique HID, pour les commandes propres au modèle (calibration interne, mémoire).
    pub fn hid(&self) -> Option<&HidDevice> {
        match self {
            Source::Hid { dev, .. } => Some(dev),
            _ => None,
        }
    }

    /// Indice XInput de notre manette virtuelle : à ne jamais lire comme manette physique.
    pub fn avoid_xinput(&mut self, index: Option<u32>) {
        if let Source::XInput(r) = self {
            r.avoid = index;
        }
    }

    /// Attend le prochain état (au plus `timeout_ms`). `Ok(None)` : rien de nouveau.
    /// `Err` : manette perdue.
    pub fn read(&mut self, timeout_ms: i32) -> io::Result<Option<Frame>> {
        match self {
            Source::Hid { dev, model } => {
                let mut buf = [0u8; 128];
                let n = dev.read_timeout(&mut buf, timeout_ms).map_err(io::Error::other)?;
                let r = &buf[..n];
                Ok(model.parse(r).zip(model.buttons(r)).map(|(raw, (buttons, lt, rt))| Frame { raw, buttons, lt, rt }))
            }
            Source::Generic { dev, parser, buf } => {
                let n = dev.read_timeout(buf, timeout_ms).map_err(io::Error::other)?;
                Ok(if n == 0 { None } else { parser.parse(&buf[..n]) })
            }
            Source::XInput(r) => Ok(r.read(Duration::from_millis(timeout_ms.max(0) as u64))),
        }
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn u16_from_i16(v: i16) -> u16 {
    (v as i32 + 32768) as u16
}

/// shortcut: pas d'XInput ni de parseur HID générique hors Windows ; ces manettes n'y sont pas listées.
#[cfg(not(windows))]
pub mod xinput {
    use super::*;
    pub fn state(_: u32) -> Option<()> {
        None
    }
    pub fn wired(_: u32) -> Option<bool> {
        None
    }
    pub struct Reader {
        pub(super) avoid: Option<u32>,
    }
    impl Reader {
        pub fn new(_: u32) -> Self {
            Self { avoid: None }
        }
        pub fn read(&mut self, timeout: Duration) -> Option<Frame> {
            std::thread::sleep(timeout);
            None
        }
    }
}

#[cfg(not(windows))]
pub mod generic {
    use super::*;
    pub struct Parser;
    impl Parser {
        pub fn new(_: &str) -> io::Result<Self> {
            Err(io::Error::other("manettes génériques : Windows uniquement"))
        }
        pub fn parse(&mut self, _: &[u8]) -> Option<Frame> {
            None
        }
    }
}

#[cfg(windows)]
pub mod xinput {
    use super::*;
    use windows_sys::Win32::UI::Input::XboxController::{
        XInputGetBatteryInformation, XInputGetState, BATTERY_DEVTYPE_GAMEPAD, BATTERY_TYPE_DISCONNECTED, BATTERY_TYPE_UNKNOWN,
        BATTERY_TYPE_WIRED, XINPUT_BATTERY_INFORMATION, XINPUT_STATE,
    };

    /// Filaire ? Déduit du type de batterie qu'XInput rapporte (None si inconnu).
    pub fn wired(i: u32) -> Option<bool> {
        let mut b: XINPUT_BATTERY_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { XInputGetBatteryInformation(i, BATTERY_DEVTYPE_GAMEPAD, &mut b) } != 0 {
            return None;
        }
        match b.BatteryType {
            t if t == BATTERY_TYPE_WIRED => Some(true),
            t if t == BATTERY_TYPE_DISCONNECTED || t == BATTERY_TYPE_UNKNOWN => None,
            _ => Some(false),
        }
    }

    pub fn state(i: u32) -> Option<XINPUT_STATE> {
        let mut s: XINPUT_STATE = unsafe { std::mem::zeroed() };
        (unsafe { XInputGetState(i, &mut s) } == 0).then_some(s)
    }

    pub struct Reader {
        index: Option<u32>,
        pub(super) avoid: Option<u32>,
        last_packet: Option<u32>,
        last_scan: Instant,
    }

    impl Reader {
        pub fn new(index: u32) -> Self {
            Self { index: Some(index), avoid: None, last_packet: None, last_scan: Instant::now() }
        }

        /// XInput n'a pas d'événements : on l'interroge toutes les 0,5 ms et on renvoie chaque
        /// nouvel état. Si la manette disparaît (masquage, redémarrage), on la recherche
        /// sur les autres indices, en évitant notre manette virtuelle.
        pub fn read(&mut self, timeout: Duration) -> Option<Frame> {
            let deadline = Instant::now() + timeout;
            loop {
                if self.index.is_none() && self.last_scan.elapsed() > Duration::from_millis(100) {
                    self.last_scan = Instant::now();
                    self.index = (0..4).find(|&i| Some(i) != self.avoid && state(i).is_some());
                    self.last_packet = None;
                }
                if let Some(i) = self.index.filter(|&i| Some(i) != self.avoid) {
                    match state(i) {
                        Some(s) if Some(s.dwPacketNumber) != self.last_packet => {
                            self.last_packet = Some(s.dwPacketNumber);
                            let g = s.Gamepad;
                            return Some(Frame {
                                raw: [g.sThumbLX, g.sThumbLY, g.sThumbRX, g.sThumbRY].map(u16_from_i16),
                                buttons: g.wButtons,
                                lt: g.bLeftTrigger,
                                rt: g.bRightTrigger,
                            });
                        }
                        Some(_) => {}
                        None => self.index = None,
                    }
                } else {
                    self.index = None;
                }
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_micros(500));
            }
        }
    }
}

#[cfg(windows)]
pub mod generic {
    //! Lecture d'une manette HID quelconque via HidP (le parseur de descripteurs de Windows).
    use super::*;
    use crate::device::xbtn::{self, A, B, BACK, DOWN, GUIDE, LB, LEFT, LS, RB, RIGHT, RS, START, UP};
    use windows_sys::Win32::Devices::HumanInterfaceDevice::*;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};

    const PAGE_DESKTOP: u16 = 0x01;
    const PAGE_SIM: u16 = 0x02;
    const PAGE_BUTTON: u16 = 0x09;
    const X: u16 = 0x30;
    const Y: u16 = 0x31;
    const Z: u16 = 0x32;
    const RX: u16 = 0x33;
    const RY: u16 = 0x34;
    const RZ: u16 = 0x35;
    const HAT: u16 = 0x39;
    const ACCEL: u16 = 0xC4;
    const BRAKE: u16 = 0xC5;

    #[derive(Clone, Copy, Debug)]
    struct Axis {
        page: u16,
        usage: u16,
        min: i32,
        max: i32,
        bits: u16,
    }

    pub struct Parser {
        data: isize,
        numbered: bool,
        report_len: usize,
        axes: Vec<Axis>,
        /// Paire droite choisie au premier report : (Z, Rz) ou (Rx, Ry), selon laquelle est au centre.
        right: Option<[u16; 2]>,
        usages: Vec<u16>,
    }

    // SAFETY : les données pré-analysées ne sont qu'un bloc mémoire en lecture, libéré au Drop.
    unsafe impl Send for Parser {}

    impl Parser {
        pub fn new(path: &str) -> io::Result<Self> {
            let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
            // Accès 0 : suffit pour lire le descripteur, même si un autre programme tient la manette.
            let h = unsafe {
                CreateFileW(wide.as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut())
            };
            if h == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let mut data: PHIDP_PREPARSED_DATA = 0;
            let ok = unsafe { HidD_GetPreparsedData(h, &mut data) };
            unsafe { CloseHandle(h) };
            if ok == 0 {
                return Err(io::Error::other("descripteur HID illisible"));
            }
            let mut caps: HIDP_CAPS = unsafe { std::mem::zeroed() };
            unsafe { HidP_GetCaps(data, &mut caps) };
            let mut n = caps.NumberInputValueCaps;
            let mut vcaps: Vec<HIDP_VALUE_CAPS> = vec![unsafe { std::mem::zeroed() }; n as usize];
            unsafe { HidP_GetValueCaps(HidP_Input, vcaps.as_mut_ptr(), &mut n, data) };
            vcaps.truncate(n as usize);
            let axes = vcaps
                .iter()
                .filter(|c| c.IsRange == 0)
                .map(|c| Axis {
                    page: c.UsagePage,
                    usage: unsafe { c.Anonymous.NotRange.Usage },
                    min: c.LogicalMin,
                    max: c.LogicalMax,
                    bits: c.BitSize,
                })
                .filter(|a| matches!((a.page, a.usage), (PAGE_DESKTOP, X..=RZ | HAT) | (PAGE_SIM, ACCEL | BRAKE)))
                .collect::<Vec<_>>();
            let has = |u| axes.iter().any(|a| a.page == PAGE_DESKTOP && a.usage == u);
            if !(has(X) && has(Y)) {
                unsafe { HidD_FreePreparsedData(data) };
                return Err(io::Error::other("manette sans axes X/Y"));
            }
            Ok(Self {
                data,
                numbered: vcaps.iter().any(|c| c.ReportID != 0),
                report_len: caps.InputReportByteLength as usize,
                axes,
                right: None,
                usages: vec![0; 64],
            })
        }

        fn axis(&self, page: u16, usage: u16) -> Option<Axis> {
            self.axes.iter().copied().find(|a| a.page == page && a.usage == usage)
        }

        fn value(&self, report: &mut [u8], a: Axis) -> Option<i32> {
            let mut v = 0u32;
            let st = unsafe {
                HidP_GetUsageValue(HidP_Input, a.page, 0, a.usage, &mut v, self.data, report.as_mut_ptr(), report.len() as u32)
            };
            if st != HIDP_STATUS_SUCCESS {
                return None;
            }
            // Valeur brute sur `bits` bits : on étend le signe si l'axe est signé.
            let v = if a.min < 0 && a.bits < 32 && v & (1 << (a.bits - 1)) != 0 { v as i32 - (1 << a.bits) } else { v as i32 };
            Some(v)
        }

        /// Position sur 0..=65535.
        fn scaled(&self, report: &mut [u8], a: Axis) -> Option<u16> {
            let v = self.value(report, a)?;
            let span = (a.max - a.min).max(1) as f64;
            Some((((v - a.min) as f64 / span).clamp(0.0, 1.0) * 65535.0).round() as u16)
        }

        pub fn parse(&mut self, data: &[u8]) -> Option<Frame> {
            // hidapi retire l'octet d'identifiant 0 des manettes à report unique : HidP en a besoin.
            let mut report = vec![0u8; self.report_len.max(data.len() + 1)];
            if self.numbered {
                report[..data.len()].copy_from_slice(data);
            } else {
                report[1..=data.len()].copy_from_slice(data);
            }
            let get = |s: &Self, r: &mut [u8], u| s.axis(PAGE_DESKTOP, u).and_then(|a| s.scaled(r, a));
            let (lx, ly) = (get(self, &mut report, X)?, get(self, &mut report, Y)?);

            if self.right.is_none() {
                // Un stick repose au milieu, une gâchette à une extrémité.
                let off_center = |s: &Self, r: &mut [u8], pair: [u16; 2]| -> Option<f64> {
                    let a = get(s, r, pair[0])?;
                    let b = get(s, r, pair[1])?;
                    Some(((a as f64 - 32767.5).abs()).max((b as f64 - 32767.5).abs()))
                };
                let zr = off_center(self, &mut report, [Z, RZ]);
                let rxy = off_center(self, &mut report, [RX, RY]);
                self.right = Some(match (zr, rxy) {
                    (Some(a), Some(b)) if b < a => [RX, RY],
                    (Some(_), _) => [Z, RZ],
                    (None, Some(_)) => [RX, RY],
                    (None, None) => [0, 0],
                });
            }
            let right = self.right.unwrap();
            let (rx, ry) = match right {
                [0, 0] => (32768, 32768),
                [a, b] => (get(self, &mut report, a).unwrap_or(32768), get(self, &mut report, b).unwrap_or(32768)),
            };
            // Gâchettes : la paire non utilisée par le stick droit, ou les axes « simulation ».
            let trig_pair = if right == [Z, RZ] { [RX, RY] } else { [Z, RZ] };
            let trig = |s: &Self, r: &mut [u8], page, u| s.axis(page, u).and_then(|a| s.scaled(r, a)).map(|v| (v >> 8) as u8);
            let lt = trig(self, &mut report, PAGE_DESKTOP, trig_pair[0]).or_else(|| trig(self, &mut report, PAGE_SIM, BRAKE)).unwrap_or(0);
            let rt = trig(self, &mut report, PAGE_DESKTOP, trig_pair[1]).or_else(|| trig(self, &mut report, PAGE_SIM, ACCEL)).unwrap_or(0);

            let mut buttons = 0u16;
            if let Some(h) = self.axis(PAGE_DESKTOP, HAT) {
                if let Some(v) = self.value(&mut report, h) {
                    // 8 positions dans le sens horaire depuis le haut ; hors bornes = relâché.
                    if (h.min..=h.max).contains(&v) && h.max - h.min >= 7 {
                        buttons |= [UP, UP | RIGHT, RIGHT, DOWN | RIGHT, DOWN, DOWN | LEFT, LEFT, UP | LEFT][(v - h.min) as usize % 8];
                    }
                }
            }
            let mut n = self.usages.len() as u32;
            let st = unsafe {
                HidP_GetUsages(HidP_Input, PAGE_BUTTON, 0, self.usages.as_mut_ptr(), &mut n, self.data, report.as_mut_ptr(), report.len() as u32)
            };
            if st == HIDP_STATUS_SUCCESS {
                // Ordre le plus répandu (manettes Xbox en Bluetooth et de nombreuses compatibles).
                const MAP: [u16; 11] = [A, B, xbtn::X, xbtn::Y, LB, RB, BACK, START, LS, RS, GUIDE];
                for &u in &self.usages[..n as usize] {
                    if let Some(m) = MAP.get((u as usize).wrapping_sub(1)) {
                        buttons |= m;
                    }
                }
            }
            Some(Frame { raw: [lx, ly, rx, ry], buttons, lt, rt })
        }
    }

    impl Drop for Parser {
        fn drop(&mut self) {
            unsafe { HidD_FreePreparsedData(self.data) };
        }
    }
}
