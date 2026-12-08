//! Intégration à Windows : icône de l'application, notifications (bulle de la
//! zone de notification, affichée comme une notification Windows) et lancement
//! au démarrage de la session.

use std::sync::Arc;

/// Argument ajouté quand Windows lance l'application à l'ouverture de session.
pub const STARTUP_ARG: &str = "--demarrage";

/// Icône de l'application (RVBA, `n`×`n`) : disque sombre cerclé de cyan,
/// une flèche qui monte et une qui descend.
pub fn icon_rgba(n: u32) -> Vec<u8> {
    let mut out = vec![0u8; (n * n * 4) as usize];
    let f = n as f32;
    let (cx, cy) = (f / 2.0, f / 2.0);
    let r = f * 0.47;
    let ring = f * 0.075;
    // Formes de la flèche : tige puis pointe, en coordonnées relatives (0..1)
    let arrow = |x: f32, y: f32, ax: f32, up: bool| -> bool {
        let (x, y) = (x / f, y / f);
        let y = if up { y } else { 1.0 - y };
        let shaft = (x - ax).abs() < 0.045 && y > 0.40 && y < 0.74;
        let head = y > 0.24 && y <= 0.44 && (x - ax).abs() < (y - 0.24) * 0.85;
        shaft || head
    };
    const SS: u32 = 4;
    for py in 0..n {
        for px in 0..n {
            let mut acc = [0f32; 4];
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = px as f32 + (sx as f32 + 0.5) / SS as f32;
                    let y = py as f32 + (sy as f32 + 0.5) / SS as f32;
                    let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
                    let c: Option<[f32; 3]> = if d > r {
                        None
                    } else if arrow(x, y, 0.38, true) {
                        Some([0.13, 0.83, 0.93])
                    } else if arrow(x, y, 0.62, false) {
                        Some([0.93, 0.96, 1.0])
                    } else if d > r - ring {
                        Some([0.13, 0.83, 0.93])
                    } else {
                        // Fond : léger dégradé vers le haut
                        let t = (y / f).clamp(0.0, 1.0);
                        Some([0.04 + 0.03 * (1.0 - t), 0.07 + 0.05 * (1.0 - t), 0.12 + 0.08 * (1.0 - t)])
                    };
                    if let Some(c) = c {
                        acc[0] += c[0];
                        acc[1] += c[1];
                        acc[2] += c[2];
                        acc[3] += 1.0;
                    }
                }
            }
            let i = ((py * n + px) * 4) as usize;
            if acc[3] > 0.0 {
                for k in 0..3 {
                    out[i + k] = (acc[k] / acc[3] * 255.0).round() as u8;
                }
                out[i + 3] = (acc[3] / (SS * SS) as f32 * 255.0).round() as u8;
            }
        }
    }
    out
}

/// Notifications Windows (rien ailleurs).
pub struct Notifier {
    #[cfg(windows)]
    shared: Option<Arc<win::Shared>>,
}

impl Notifier {
    /// `on_click` : appelé quand l'utilisateur clique la notification ou l'icône.
    pub fn start(on_click: Arc<dyn Fn() + Send + Sync>) -> Notifier {
        #[cfg(windows)]
        {
            Notifier { shared: win::start(on_click) }
        }
        #[cfg(not(windows))]
        {
            let _ = on_click;
            Notifier {}
        }
    }

    /// Nombre de notifications acceptées par Windows.
    pub fn shown(&self) -> u32 {
        #[cfg(windows)]
        if let Some(s) = &self.shared {
            return s.shown.load(std::sync::atomic::Ordering::SeqCst);
        }
        0
    }

    pub fn show(&self, title: &str, body: &str) {
        #[cfg(windows)]
        if let Some(s) = &self.shared {
            win::show(s, title, body);
        }
        #[cfg(not(windows))]
        let _ = (title, body);
    }
}

impl Drop for Notifier {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Some(s) = &self.shared {
            win::remove(s);
        }
    }
}

/// Lance (ou plus) l'application à l'ouverture de la session Windows.
pub fn set_autostart(on: bool) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        win::set_autostart(on)
    }
    #[cfg(not(windows))]
    {
        let _ = on;
        Ok(())
    }
}

/// Empêche (ou plus) la mise en veille automatique du PC. L'écran peut s'éteindre ;
/// seule la veille, qui couperait les transferts, est retenue. À appeler depuis un
/// fil qui dure (celui de l'interface) : Windows rattache la demande au fil.
pub fn keep_awake(on: bool) {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Power::*;
        SetThreadExecutionState(if on { ES_CONTINUOUS | ES_SYSTEM_REQUIRED } else { ES_CONTINUOUS });
    }
    #[cfg(not(windows))]
    let _ = on;
}

/// Une autre copie de l'application est déjà ouverte : sa fenêtre est remise au
/// premier plan. `false` si elle n'a pas été trouvée.
pub fn focus_other_instance() -> bool {
    #[cfg(windows)]
    {
        // SAFETY : énumération des fenêtres, sans pointeur conservé.
        unsafe { win::focus_window(false) }
    }
    #[cfg(not(windows))]
    false
}

#[cfg(windows)]
mod win {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};

    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Registry::*;
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::Shell::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    const WM_TRAY: u32 = WM_APP + 1;
    const WM_WAKE: u32 = WM_APP + 2;

    pub struct Shared {
        queue: Mutex<VecDeque<(String, String)>>,
        hwnd: AtomicIsize,
        icon: AtomicIsize,
        added: AtomicBool,
        /// Notifications acceptées par Windows (vérification)
        pub shown: std::sync::atomic::AtomicU32,
        on_click: Arc<dyn Fn() + Send + Sync>,
    }

    static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn copy(dst: &mut [u16], s: &str) {
        let w: Vec<u16> = s.encode_utf16().take(dst.len() - 1).collect();
        dst[..w.len()].copy_from_slice(&w);
        dst[w.len()] = 0;
    }

    pub fn start(on_click: Arc<dyn Fn() + Send + Sync>) -> Option<Arc<Shared>> {
        let shared = Arc::new(Shared { queue: Mutex::new(VecDeque::new()), hwnd: AtomicIsize::new(0), icon: AtomicIsize::new(0), added: AtomicBool::new(false), shown: Default::default(), on_click });
        SHARED.set(shared.clone()).ok()?;
        let s = shared.clone();
        std::thread::Builder::new()
            .name("notifications".into())
            .spawn(move || {
                // SAFETY : appels Win32 classiques ; les chaînes vivent pendant les appels,
                // la fenêtre et la boucle de messages restent sur ce fil.
                unsafe {
                    let hinst = GetModuleHandleW(std::ptr::null());
                    let class = wide("TransfertFichierNotifications");
                    let wc = WNDCLASSW { lpfnWndProc: Some(proc_), hInstance: hinst, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
                    RegisterClassW(&wc);
                    let hwnd = CreateWindowExW(0, class.as_ptr(), class.as_ptr(), 0, 0, 0, 0, 0, HWND_MESSAGE, std::ptr::null_mut(), hinst, std::ptr::null());
                    if hwnd.is_null() {
                        return;
                    }
                    s.icon.store(make_icon(32) as isize, Ordering::SeqCst);
                    s.hwnd.store(hwnd as isize, Ordering::SeqCst);
                    // Notifications demandées avant que la fenêtre existe
                    PostMessageW(hwnd, WM_WAKE, 0, 0);
                    let mut msg: MSG = std::mem::zeroed();
                    while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            })
            .ok()?;
        Some(shared)
    }

    pub fn show(s: &Shared, title: &str, body: &str) {
        if let Ok(mut q) = s.queue.lock() {
            q.push_back((title.to_string(), body.to_string()));
            while q.len() > 5 {
                q.pop_front();
            }
        }
        let hwnd = s.hwnd.load(Ordering::SeqCst);
        if hwnd != 0 {
            // SAFETY : fenêtre créée par notre fil, message sans pointeur.
            unsafe {
                PostMessageW(hwnd as HWND, WM_WAKE, 0, 0);
            }
        }
    }

    fn base(s: &Shared) -> NOTIFYICONDATAW {
        // SAFETY : structure de données simple, remplie ci-dessous.
        let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = s.hwnd.load(Ordering::SeqCst) as HWND;
        nid.uID = 1;
        nid
    }

    pub fn remove(s: &Shared) {
        if s.added.swap(false, Ordering::SeqCst) {
            let nid = base(s);
            // SAFETY : structure valide pendant l'appel.
            unsafe {
                Shell_NotifyIconW(NIM_DELETE, &nid);
            }
        }
    }

    unsafe fn show_pending(s: &Shared) {
        let items: Vec<(String, String)> = s.queue.lock().map(|mut q| q.drain(..).collect()).unwrap_or_default();
        for (title, body) in items {
            let icon = s.icon.load(Ordering::SeqCst) as HICON;
            let add = || {
                let mut nid = base(s);
                nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
                nid.uCallbackMessage = WM_TRAY;
                nid.hIcon = icon;
                copy(&mut nid.szTip, "Transfert Fichier");
                let ok = Shell_NotifyIconW(NIM_ADD, &nid) != 0;
                s.added.store(ok, Ordering::SeqCst);
                ok
            };
            if !s.added.load(Ordering::SeqCst) && !add() {
                return;
            }
            let mut nid = base(s);
            nid.uFlags = NIF_INFO;
            copy(&mut nid.szInfoTitle, &title);
            copy(&mut nid.szInfo, &body);
            // Respecte le mode « Ne pas déranger » de Windows
            nid.dwInfoFlags = NIIF_USER | NIIF_LARGE_ICON | NIIF_RESPECT_QUIET_TIME;
            nid.hBalloonIcon = icon;
            // L'icône a pu disparaître (l'Explorateur Windows a redémarré) : on la remet
            let ok = Shell_NotifyIconW(NIM_MODIFY, &nid) != 0 || (add() && Shell_NotifyIconW(NIM_MODIFY, &nid) != 0);
            if ok {
                s.shown.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        let Some(s) = SHARED.get() else { return DefWindowProcW(hwnd, msg, wp, lp) };
        match msg {
            WM_WAKE => {
                show_pending(s);
                0
            }
            WM_TRAY => {
                let ev = (lp as u32) & 0xFFFF;
                if ev == NIN_BALLOONUSERCLICK || ev == WM_LBUTTONUP {
                    focus_app();
                    (s.on_click)();
                }
                0
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }

    /// Ramène la fenêtre principale au premier plan (même réduite).
    unsafe fn focus_app() {
        focus_window(true);
    }

    /// Fenêtre « Transfert Fichier » de ce programme (`own`) ou d'une autre copie déjà
    /// ouverte : remise au premier plan. `true` si elle a été trouvée.
    pub unsafe fn focus_window(own: bool) -> bool {
        static FOUND: AtomicBool = AtomicBool::new(false);
        unsafe extern "system" fn each(hwnd: HWND, own: LPARAM) -> BOOL {
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if (pid == GetCurrentProcessId()) != (own != 0) || IsWindowVisible(hwnd) == 0 {
                return 1;
            }
            let mut buf = [0u16; 64];
            let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if String::from_utf16_lossy(&buf[..n.max(0) as usize]) != "Transfert Fichier" {
                return 1;
            }
            // Même titre qu'une fenêtre de l'Explorateur ouverte sur le dossier de réception
            // (« Transfert Fichier ») : seule une fenêtre de l'application compte
            let mut class = [0u16; 64];
            let n = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
            if String::from_utf16_lossy(&class[..n.max(0) as usize]) != "Window Class" {
                return 1;
            }
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd);
            FOUND.store(true, Ordering::SeqCst);
            0
        }
        FOUND.store(false, Ordering::SeqCst);
        EnumWindows(Some(each), own as LPARAM);
        FOUND.load(Ordering::SeqCst)
    }

    /// Icône Windows (`n`×`n`) dessinée à partir de [`super::icon_rgba`].
    unsafe fn make_icon(n: u32) -> HICON {
        let rgba = super::icon_rgba(n);
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = n as i32;
        bmi.bmiHeader.biHeight = -(n as i32); // de haut en bas
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let dc = GetDC(std::ptr::null_mut());
        let color = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        ReleaseDC(std::ptr::null_mut(), dc);
        if color.is_null() || bits.is_null() {
            return std::ptr::null_mut();
        }
        // RVBA vers BVRA, couleurs prémultipliées non nécessaires pour une icône 32 bits
        let dst = std::slice::from_raw_parts_mut(bits as *mut u8, rgba.len());
        for (d, s) in dst.chunks_exact_mut(4).zip(rgba.chunks_exact(4)) {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = s[3];
        }
        let mask_bits = vec![0u8; ((n + 15) / 16 * 2 * n) as usize];
        let mask = CreateBitmap(n as i32, n as i32, 1, 1, mask_bits.as_ptr() as *const _);
        let info = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&info);
        DeleteObject(color);
        DeleteObject(mask);
        icon
    }

    pub fn set_autostart(on: bool) -> anyhow::Result<()> {
        let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
        let name = wide("Transfert Fichier");
        let exe = std::env::current_exe()?;
        let value = wide(&format!("\"{}\" {}", exe.display(), super::STARTUP_ARG));
        // SAFETY : clé ouverte puis refermée ici, chaînes valides pendant les appels.
        unsafe {
            let mut h: HKEY = std::ptr::null_mut();
            let r = RegOpenKeyExW(HKEY_CURRENT_USER, key.as_ptr(), 0, KEY_SET_VALUE, &mut h);
            if r != ERROR_SUCCESS {
                anyhow::bail!("registre inaccessible (erreur {r})");
            }
            let r = if on {
                RegSetValueExW(h, name.as_ptr(), 0, REG_SZ, value.as_ptr() as *const u8, (value.len() * 2) as u32)
            } else {
                match RegDeleteValueW(h, name.as_ptr()) {
                    ERROR_FILE_NOT_FOUND => ERROR_SUCCESS,
                    r => r,
                }
            };
            RegCloseKey(h);
            if r != ERROR_SUCCESS {
                anyhow::bail!("lancement au démarrage non modifié (erreur {r})");
            }
        }
        Ok(())
    }
}
