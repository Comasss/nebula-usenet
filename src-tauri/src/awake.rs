// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! Que el equipo no se suspenda solo a mitad de una descarga, igual que no lo hace con un vídeo. No impide
//! apagar la pantalla ni suspenderlo a mano.
use parking_lot::Mutex;
use std::time::{Duration, Instant};

/// Entre una descarga y la siguiente no se suelta.
const LINGER: Duration = Duration::from_secs(30);

struct State {
    hold: Option<imp::Hold>,
    last_used: Option<Instant>,
    /// No se ha podido: no se vuelve a intentar cada dos segundos.
    broken: bool,
}

static STATE: Mutex<State> = Mutex::new(State { hold: None, last_used: None, broken: false });

/// Se llama cada pocos segundos con lo que haga falta en ese momento.
pub fn set(on: bool) {
    let mut st = STATE.lock();
    if on {
        st.last_used = Some(Instant::now());
        if st.broken || st.hold.as_mut().is_some_and(|h| h.alive()) {
            return;
        }
        // Tenía uno y ha dejado de valer: no se insiste.
        let lost = st.hold.take().is_some();
        st.hold = if lost { None } else { imp::Hold::new() };
        st.broken = st.hold.is_none();
    } else if st.hold.is_some() && st.last_used.is_none_or(|t| t.elapsed() >= LINGER) {
        st.hold = None;
    }
}

/// Lo suelta ya: el equipo se va a suspender a propósito.
pub fn release() {
    STATE.lock().hold = None;
}

#[cfg(windows)]
mod imp {
    use std::sync::mpsc::{channel, Sender};
    use windows_sys::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED};

    /// Windows lo apunta por hilo: uno que solo existe para esto, y al acabar se olvida.
    pub struct Hold(#[allow(dead_code)] Sender<()>);

    impl Hold {
        pub fn new() -> Option<Self> {
            let (tx, rx) = channel::<()>();
            std::thread::Builder::new()
                .name("awake".into())
                .spawn(move || {
                    unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
                    let _ = rx.recv();
                    unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
                })
                .ok()?;
            Some(Self(tx))
        }

        pub fn alive(&mut self) -> bool {
            true
        }
    }
}

#[cfg(unix)]
mod imp {
    use std::process::{Child, Command, Stdio};

    /// Un programa del sistema que lo impide mientras está abierto. Se cierra solo si Nebula muere.
    pub struct Hold(Child);

    impl Hold {
        pub fn new() -> Option<Self> {
            let pid = std::process::id().to_string();
            #[cfg(target_os = "macos")]
            let mut cmd = {
                let mut c = Command::new("caffeinate");
                c.args(["-i", "-w", &pid]);
                c
            };
            #[cfg(not(target_os = "macos"))]
            let mut cmd = {
                let mut c = Command::new("systemd-inhibit");
                c.args(["--what=sleep:idle", "--mode=block", "--who=Nebula", &format!("--why={}", t!("awake.why"))]);
                c.args(["tail", &format!("--pid={pid}"), "-f", "/dev/null"]);
                crate::unixint::outside(&mut c);
                c
            };
            cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok().map(Self)
        }

        pub fn alive(&mut self) -> bool {
            matches!(self.0.try_wait(), Ok(None))
        }
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            // Con SIGTERM systemd-inhibit cierra también lo que lanzó.
            unsafe { libc::kill(self.0.id() as i32, libc::SIGTERM) };
            let _ = self.0.wait();
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn it_does_not_insist() {
        // En las pruebas no suele haber sesión de systemd: lo importante es que no se quede reintentando.
        for _ in 0..3 {
            set(true);
        }
        std::thread::sleep(Duration::from_millis(300));
        set(true);
        set(true);
        let st = STATE.lock();
        assert!(st.broken || st.hold.is_some());
        drop(st);
        release();
        assert!(STATE.lock().hold.is_none());
    }
}
