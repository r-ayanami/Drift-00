use hidapi::{HidDevice, HidResult};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    Ds4,
    DualSense,
    SwitchPro,
    JoyConL,
    JoyConR,
    /// Manette XInput (Xbox et compatibles), lue via l'API XInput.
    Xbox,
    /// Toute autre manette HID, lue via son descripteur HID.
    Generic,
}

impl Model {
    pub fn from_ids(vid: u16, pid: u16) -> Option<Self> {
        match (vid, pid) {
            (0x054C, 0x05C4 | 0x09CC | 0x0BA0) => Some(Model::Ds4), // v1, v2, dongle sans fil
            (0x054C, 0x0CE6 | 0x0DF2) => Some(Model::DualSense),     // DualSense, Edge
            (0x057E, 0x2009) => Some(Model::SwitchPro),
            (0x057E, 0x2006) => Some(Model::JoyConL),
            (0x057E, 0x2007) => Some(Model::JoyConR),
            _ => None,
        }
    }

    /// Sticks physiquement présents : [gauche, droit].
    pub fn sticks(self) -> [bool; 2] {
        match self {
            Model::JoyConL => [true, false],
            Model::JoyConR => [false, true],
            _ => [true, true],
        }
    }

    /// (centre nominal, demi-course nominale, Y vers le bas) en unités brutes.
    /// Sert seulement aux seuils avant calibration ; les vraies valeurs sortent de l'analyse.
    pub fn nominal(self) -> (f32, f32, bool) {
        match self {
            Model::Ds4 | Model::DualSense => (127.5, 127.5, true), // 8 bits
            // Ramenées sur 16 bits par source.rs. XInput : Y vers le haut ; HID générique : Y vers le bas.
            Model::Xbox => (32767.5, 32767.5, false),
            Model::Generic => (32767.5, 32767.5, true),
            _ => (2048.0, 1500.0, false), // 12 bits ; course typique d'un stick Switch ≈ ±1500
        }
    }

    /// Position normalisée (≈ [-1, 1], Y vers le haut) d'un stick, selon le calibrage nominal.
    pub fn normalize(self, raw: [u16; 4], stick: usize) -> [f32; 2] {
        let (c, h, y_down) = self.nominal();
        let x = (raw[2 * stick] as f32 - c) / h;
        let y = (raw[2 * stick + 1] as f32 - c) / h;
        [x, if y_down { -y } else { y }]
    }

    pub fn is_switch(self) -> bool {
        matches!(self, Model::SwitchPro | Model::JoyConL | Model::JoyConR)
    }

    /// Passe la manette en mode report complet.
    pub fn init(self, dev: &HidDevice) -> HidResult<()> {
        if matches!(self, Model::Xbox | Model::Generic) {
            return Ok(());
        }
        if !self.is_switch() {
            // Lire le feature report de calibration fait passer le BT en reports étendus (0x11 / 0x31),
            // sinon la DualSense BT envoie un 0x01 simplifié à la disposition différente. Sans effet en USB.
            let mut f = [0u8; 64];
            f[0] = if self == Model::Ds4 { 0x02 } else { 0x05 };
            let _ = dev.get_feature_report(&mut f);
            return Ok(());
        }
        let mut buf = [0u8; 64];
        // USB uniquement : handshake + « HID only » (sinon pas de reports). En BT ces writes échouent : ignoré.
        for cmd in [[0x80u8, 0x02], [0x80, 0x04]] {
            if dev.write(&cmd).is_ok() {
                let _ = dev.read_timeout(&mut buf, 100);
            }
        }
        // Sous-commande 0x03 = mode de report 0x30 (complet, sticks 12 bits). Rumble neutre.
        dev.write(&[0x01, 0x00, 0x00, 0x01, 0x40, 0x40, 0x00, 0x01, 0x40, 0x40, 0x03, 0x30])?;
        Ok(())
    }

    /// Valeurs brutes [lx, ly, rx, ry] d'un input report, ou None si ce n'en est pas un.
    pub fn parse(self, r: &[u8]) -> Option<[u16; 4]> {
        if matches!(self, Model::Xbox | Model::Generic) {
            return None; // lus par source.rs
        }
        if self.is_switch() {
            // 0x30 standard, 0x21 réponse de sous-commande, 0x31 NFC : sticks aux mêmes offsets.
            if !matches!(r.first()?, 0x30 | 0x21 | 0x31) {
                return None;
            }
            let s = r.get(6..12)?;
            let unpack = |b: &[u8]| {
                [
                    b[0] as u16 | ((b[1] as u16 & 0x0F) << 8),
                    (b[1] as u16 >> 4) | ((b[2] as u16) << 4),
                ]
            };
            let (l, rr) = (unpack(&s[0..3]), unpack(&s[3..6]));
            return Some([l[0], l[1], rr[0], rr[1]]);
        }
        let off = self.sony_offset(r)?;
        let s = r.get(off..off + 4)?;
        Some([s[0] as u16, s[1] as u16, s[2] as u16, s[3] as u16])
    }

    /// Début des sticks dans un report Sony.
    fn sony_offset(self, r: &[u8]) -> Option<usize> {
        match (self, r.first()?) {
            (_, 0x01) => Some(1),              // USB, ou DS4 BT simple (même disposition)
            (Model::Ds4, 0x11) => Some(3),     // DS4 BT étendu
            (Model::DualSense, 0x31) => Some(2), // DualSense BT étendu
            _ => None,
        }
    }

    /// Boutons au format XInput, en positionnel (bas = A, droite = B, gauche = X, haut = Y),
    /// et gâchettes (lt, rt). Les gâchettes Switch sont tout-ou-rien.
    pub fn buttons(self, r: &[u8]) -> Option<(u16, u8, u8)> {
        if matches!(self, Model::Xbox | Model::Generic) {
            return None;
        }
        use xbtn::*;
        let map = |byte: u8, bits: &[(u8, u16)]| {
            bits.iter().filter(|(m, _)| byte & m != 0).fold(0u16, |acc, (_, x)| acc | x)
        };
        if self.is_switch() {
            if !matches!(r.first()?, 0x30 | 0x21 | 0x31) {
                return None;
            }
            let b = r.get(3..6)?;
            let btn = map(b[0], &[(0x01, X), (0x02, Y), (0x04, A), (0x08, B), (0x40, RB)])
                | map(b[1], &[(0x01, BACK), (0x02, START), (0x04, RS), (0x08, LS), (0x10, GUIDE)])
                | map(b[2], &[(0x01, DOWN), (0x02, UP), (0x04, RIGHT), (0x08, LEFT), (0x40, LB)]);
            let trig = |byte: u8| if byte & 0x80 != 0 { 255 } else { 0 };
            return Some((btn, trig(b[2]), trig(b[0])));
        }
        let off = self.sony_offset(r)?;
        // DS4 : boutons puis gâchettes ; DualSense : gâchettes, compteur, puis boutons.
        let (bo, to) = if self == Model::DualSense { (off + 7, off + 4) } else { (off + 4, off + 7) };
        let (b, t) = (r.get(bo..bo + 3)?, r.get(to..to + 2)?);
        let dpad = match b[0] & 0x0F {
            0 => UP,
            1 => UP | RIGHT,
            2 => RIGHT,
            3 => DOWN | RIGHT,
            4 => DOWN,
            5 => DOWN | LEFT,
            6 => LEFT,
            7 => UP | LEFT,
            _ => 0,
        };
        let btn = dpad
            | map(b[0], &[(0x10, X), (0x20, A), (0x40, B), (0x80, Y)])
            | map(b[1], &[(0x01, LB), (0x02, RB), (0x10, BACK), (0x20, START), (0x40, LS), (0x80, RS)])
            | map(b[2], &[(0x01, GUIDE)]);
        Some((btn, t[0], t[1]))
    }
}

/// Masques XInput (XINPUT_GAMEPAD_*).
pub mod xbtn {
    pub const UP: u16 = 0x0001;
    pub const DOWN: u16 = 0x0002;
    pub const LEFT: u16 = 0x0004;
    pub const RIGHT: u16 = 0x0008;
    pub const START: u16 = 0x0010;
    pub const BACK: u16 = 0x0020;
    pub const LS: u16 = 0x0040;
    pub const RS: u16 = 0x0080;
    pub const LB: u16 = 0x0100;
    pub const RB: u16 = 0x0200;
    pub const GUIDE: u16 = 0x0400;
    pub const A: u16 = 0x1000;
    pub const B: u16 = 0x2000;
    pub const X: u16 = 0x4000;
    pub const Y: u16 = 0x8000;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_switch_12bit() {
        let mut r = [0u8; 49];
        r[0] = 0x30;
        // gauche x=0x123 y=0x456, droite x=0x789 y=0xABC
        r[6..12].copy_from_slice(&[0x23, 0x61, 0x45, 0x89, 0xC7, 0xAB]);
        assert_eq!(Model::SwitchPro.parse(&r), Some([0x123, 0x456, 0x789, 0xABC]));
    }

    #[test]
    fn parse_sony_offsets() {
        assert_eq!(Model::Ds4.parse(&[0x01, 1, 2, 3, 4]), Some([1, 2, 3, 4]));
        assert_eq!(Model::Ds4.parse(&[0x11, 0xC0, 0, 1, 2, 3, 4]), Some([1, 2, 3, 4]));
        assert_eq!(Model::DualSense.parse(&[0x31, 0, 1, 2, 3, 4]), Some([1, 2, 3, 4]));
        assert_eq!(Model::Ds4.parse(&[0x31, 0, 1, 2, 3, 4]), None);
    }

    #[test]
    fn buttons_map_positionally() {
        use xbtn::*;
        // DS4 USB : hat=2 (droite) + croix, L1 + options, gâchettes 10/200.
        let ds4 = [0x01, 128, 128, 128, 128, 0x22, 0x21, 0x00, 10, 200];
        assert_eq!(Model::Ds4.buttons(&ds4), Some((RIGHT | A | LB | START, 10, 200)));
        // DualSense USB : gâchettes en off+4, boutons en off+7. Hat=8 (relâché) + triangle, PS.
        let mut ds = [0u8; 12];
        ds[0] = 0x01;
        ds[5] = 7;
        ds[6] = 9;
        ds[8] = 0x88;
        ds[10] = 0x01;
        assert_eq!(Model::DualSense.buttons(&ds), Some((Y | GUIDE, 7, 9)));
        // Switch : B (bas) + ZR, plus, haut + ZL.
        let mut sw = [0u8; 12];
        sw[0] = 0x30;
        sw[3] = 0x04 | 0x80;
        sw[4] = 0x02;
        sw[5] = 0x02 | 0x80;
        assert_eq!(Model::SwitchPro.buttons(&sw), Some((A | START | UP, 255, 255)));
    }
}
