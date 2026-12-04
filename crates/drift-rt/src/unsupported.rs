//! Hors Windows : pas de manette virtuelle ni de masquage. Mêmes signatures que sur Windows,
//! pour que l'application compile partout ; la correction en direct renvoie une erreur claire.
//! (macOS n'autorise une manette virtuelle qu'avec un pilote signé par Apple ; sur Linux,
//! uinput le permettrait : à faire.)

const WINDOWS_ONLY: &str = "La correction en direct n'est disponible que sur Windows.";

pub mod pipeline {
    use drift_core::{filter::StickFilter, source::Source};
    use std::error::Error;
    use std::sync::atomic::AtomicBool;

    #[derive(Debug, Default)]
    pub struct Stats {
        pub reports: u64,
        pub mean_us: f64,
        pub max_us: f64,
    }

    pub fn run(
        _src: &mut Source,
        _filters: [Option<StickFilter>; 2],
        _stop: &AtomicBool,
        _on_tick: impl FnMut(&[u16; 4], &[[f32; 2]; 2], u16),
    ) -> Result<Stats, Box<dyn Error>> {
        Err(super::WINDOWS_ONLY.into())
    }

    pub fn vigem_installed() -> bool {
        false
    }
}

pub mod hidhide {
    use std::io;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Access {
        Missing,
        NeedsAdmin,
        Ready,
    }

    pub fn access() -> Access {
        Access::Missing
    }

    pub fn recover() -> io::Result<()> {
        Ok(())
    }

    pub fn targets(_entry: &drift_core::source::Entry) -> (Vec<String>, Vec<String>) {
        (vec![], vec![])
    }

    #[derive(Debug)]
    pub struct Hidden;

    impl Hidden {
        pub fn hide(_instances: &[String], _restart: &[String]) -> io::Result<(Self, Option<String>)> {
            Err(io::Error::other(super::WINDOWS_ONLY))
        }
    }
}
