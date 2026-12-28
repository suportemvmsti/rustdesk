use std::{
    collections::HashMap,
    iter::FromIterator,
    sync::{Arc, Mutex},
};

use sciter::Value;

use hbb_common::{
    allow_err,
    config::{LocalConfig, PeerConfig},
    log,
};

#[cfg(not(feature = "flutter"))]
use crate::ui_session_interface::Session;
use crate::{common::get_app_name, ipc, ui_interface::*};

mod cm;
#[cfg(feature = "inline")]
pub mod inline;
pub mod remote;

#[allow(dead_code)]
type Status = (i32, bool, i64, String);

lazy_static::lazy_static! {
    // stupid workaround for https://sciter.com/forums/topic/crash-on-latest-tis-mac-sdk-sometimes/
    static ref STUPID_VALUES: Mutex<Vec<Arc<Vec<Value>>>> = Default::default();
}

#[cfg(not(feature = "flutter"))]
lazy_static::lazy_static! {
    pub static ref CUR_SESSION: Arc<Mutex<Option<Session<remote::SciterHandler>>>> = Default::default();
}

struct UIHostHandler;

pub fn start(args: &mut [String]) {
    #[cfg(target_os = "macos")]
    crate::platform::delegate::show_dock();
    #[cfg(all(target_os = "linux", feature = "inline"))]
    {
        let app_dir = std::env::var("APPDIR").unwrap_or("".to_string());
        let mut so_path = "/usr/share/rustdesk/libsciter-gtk.so".to_owned();
        for (prefix, dir) in [
            ("", "/usr"),
            ("", "/app"),
            (&app_dir, "/usr"),
            (&app_dir, "/app"),
        ]
        .iter()
        {
            let path = format!("{prefix}{dir}/share/rustdesk/libsciter-gtk.so");
            if std::path::Path::new(&path).exists() {
                so_path = path;
                break;
            }
        }
        sciter::set_library(&so_path).ok();
    }
    #[cfg(windows)]
    // Check if there is a sciter.dll nearby.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let sciter_dll_path = parent.join("sciter.dll");
            if sciter_dll_path.exists() {
                // Try to set the sciter dll.
                let p = sciter_dll_path.to_string_lossy().to_string();
                log::debug!("Found dll:{}, \n {:?}", p, sciter::set_library(&p));
            }
        }
    }
    // https://github.com/c-smile/sciter-sdk/blob/master/include/sciter-x-types.h
    // https://github.com/rustdesk/rustdesk/issues/132#issuecomment-886069737
    #[cfg(windows)]
    allow_err!(sciter::set_options(sciter::RuntimeOptions::GfxLayer(
        sciter::GFX_LAYER::WARP
    )));
    use sciter::SCRIPT_RUNTIME_FEATURES::*;
    allow_err!(sciter::set_options(sciter::RuntimeOptions::ScriptFeatures(
        ALLOW_FILE_IO as u8 | ALLOW_SOCKET_IO as u8 | ALLOW_EVAL as u8 | ALLOW_SYSINFO as u8
    )));
    let mut frame = sciter::WindowBuilder::main_window().create();
    #[cfg(windows)]
    allow_err!(sciter::set_options(sciter::RuntimeOptions::UxTheming(true)));
    frame.set_title(&crate::get_app_name());
    #[cfg(target_os = "macos")]
    crate::platform::delegate::make_menubar(frame.get_host(), args.is_empty());
    #[cfg(windows)]
    crate::platform::try_set_window_foreground(frame.get_hwnd() as _);
    let page;
    if args.len() > 1 && args[0] == "--play" {
        args[0] = "--connect".to_owned();
        let path: std::path::PathBuf = (&args[1]).into();
        let id = path
            .file_stem()
            .map(|p| p.to_str().unwrap_or(""))
            .unwrap_or("")
            .to_owned();
        args[1] = id;
    }
    if args.is_empty() {
        std::thread::spawn(move || check_zombie());
        crate::common::check_software_update();
        frame.event_handler(UI {});
        frame.sciter_handler(UIHostHandler {});
        page = "index.html";
        // Start pulse audio local server.
        #[cfg(target_os = "linux")]
        std::thread::spawn(crate::ipc::start_pa);
    } else if args[0] == "--install" {
        frame.event_handler(UI {});
        frame.sciter_handler(UIHostHandler {});
        page = "install.html";
    } else if args[0] == "--cm" {
        frame.register_behavior("connection-manager", move || {
            Box::new(cm::SciterConnectionManager::new())
        });
        page = "cm.html";
        *cm::HIDE_CM.lock().unwrap() = crate::ipc::get_config("hide_cm")
            .ok()
            .flatten()
            .unwrap_or_default()
            == "true";
    } else if (args[0] == "--connect"
        || args[0] == "--file-transfer"
        || args[0] == "--port-forward"
        || args[0] == "--rdp")
        && args.len() > 1
    {
        #[cfg(windows)]
        {
            let hw = frame.get_host().get_hwnd();
            crate::platform::windows::enable_lowlevel_keyboard(hw as _);
        }
        let mut iter = args.iter();
        let Some(cmd) = iter.next() else {
            log::error!("Failed to get cmd arg");
            return;
        };
        let cmd = cmd.to_owned();
        let Some(id) = iter.next() else {
            log::error!("Failed to get id arg");
            return;
        };
        let id = id.to_owned();
        let pass = iter.next().unwrap_or(&"".to_owned()).clone();
        let args: Vec<String> = iter.map(|x| x.clone()).collect();
        frame.set_title(&id);
        frame.register_behavior("native-remote", move || {
            let handler =
                remote::SciterSession::new(cmd.clone(), id.clone(), pass.clone(), args.clone());
            #[cfg(not(feature = "flutter"))]
            {
                *CUR_SESSION.lock().unwrap() = Some(handler.inner());
            }
            Box::new(handler)
        });
        page = "remote.html";
    } else {
        log::error!("Wrong command: {:?}", args);
        return;
    }
    #[cfg(feature = "inline")]
    {
        let html = if page == "index.html" {
            inline::get_index()
        } else if page == "cm.html" {
            inline::get_cm()
        } else if page == "install.html" {
            inline::get_install()
        } else {
            inline::get_remote()
        };
        frame.load_html(html.as_bytes(), Some(page));
    }
    #[cfg(not(feature = "inline"))]
    frame.load_file(&format!(
        "file://{}/src/ui/{}",
        std::env::current_dir()
            .map(|c| c.display().to_string())
            .unwrap_or("".to_owned()),
        page
    ));
    let hide_cm = *cm::HIDE_CM.lock().unwrap();
    if !args.is_empty() && args[0] == "--cm" && hide_cm {
        // run_app calls expand(show) + run_loop, we use collapse(hide) + run_loop instead to create a hidden window
        frame.collapse(true);
        frame.run_loop();
        return;
    }
    frame.run_app();
}

struct UI {}

impl UI {
    fn recent_sessions_updated(&self) -> bool {
        recent_sessions_updated()
    }

    fn get_id(&self) -> String {
        ipc::get_id()
    }

    fn temporary_password(&mut self) -> String {
        temporary_password()
    }

    fn update_temporary_password(&self) {
        update_temporary_password()
    }

    fn set_permanent_password(&self, password: String) {
        let _ = set_permanent_password_with_result(password);
    }

    fn is_local_permanent_password_set(&self) -> bool {
        is_local_permanent_password_set()
    }

    fn is_permanent_password_set(&self) -> bool {
        is_permanent_password_set()
    }

    fn get_remote_id(&mut self) -> String {
        LocalConfig::get_remote_id()
    }

    fn set_remote_id(&mut self, id: String) {
        LocalConfig::set_remote_id(&id);
    }

    fn goto_install(&mut self) {
        goto_install();
    }

    fn install_me(&mut self, _options: String, _path: String) {
        install_me(_options, _path, false, false);
    }

    fn update_me(&self, _path: String) {
        update_me(_path);
    }

    fn run_without_install(&self) {
        run_without_install();
    }

    fn show_run_without_install(&self) -> bool {
        show_run_without_install()
    }

    fn get_license(&self) -> String {
        get_license()
    }

    fn get_option(&self, key: String) -> String {
        get_option(key)
    }

    fn get_local_option(&self, key: String) -> String {
        get_local_option(key)
    }

    fn set_local_option(&self, key: String, value: String) {
        set_local_option(key, value);
    }

    fn peer_has_password(&self, id: String) -> bool {
        peer_has_password(id)
    }

    fn forget_password(&self, id: String) {
        forget_password(id)
    }

    fn get_peer_option(&self, id: String, name: String) -> String {
        get_peer_option(id, name)
    }

    fn set_peer_option(&self, id: String, name: String, value: String) {
        set_peer_option(id, name, value)
    }

    fn using_public_server(&self) -> bool {
        crate::using_public_server()
    }

    fn is_incoming_only(&self) -> bool {
        hbb_common::config::is_incoming_only()
    }

    pub fn is_outgoing_only(&self) -> bool {
        hbb_common::config::is_outgoing_only()
    }

    pub fn is_custom_client(&self) -> bool {
        crate::common::is_custom_client()
    }

    pub fn is_disable_settings(&self) -> bool {
        hbb_common::config::is_disable_settings()
    }

    pub fn is_disable_account(&self) -> bool {
        hbb_common::config::is_disable_account()
    }

    pub fn is_disable_installation(&self) -> bool {
        hbb_common::config::is_disable_installation()
    }

    pub fn is_disable_ab(&self) -> bool {
        hbb_common::config::is_disable_ab()
    }

    fn get_options(&self) -> Value {
        let hashmap: HashMap<String, String> =
            serde_json::from_str(&get_options()).unwrap_or_default();
        let mut m = Value::map();
        for (k, v) in hashmap {
            m.set_item(k, v);
        }
        m
    }

    fn test_if_valid_server(&self, host: String, test_with_proxy: bool) -> String {
        test_if_valid_server(host, test_with_proxy)
    }

    fn get_sound_inputs(&self) -> Value {
        Value::from_iter(get_sound_inputs())
    }

    fn set_options(&self, v: Value) {
        let mut m = HashMap::new();
        for (k, v) in v.items() {
            if let Some(k) = k.as_string() {
                if let Some(v) = v.as_string() {
                    if !v.is_empty() {
                        m.insert(k, v);
                    }
                }
            }
        }
        set_options(m);
    }

    fn set_option(&self, key: String, value: String) {
        set_option(key, value);
    }

    fn install_path(&mut self) -> String {
        install_path()
    }

    fn install_options(&self) -> String {
        install_options()
    }

    fn get_socks(&self) -> Value {
        Value::from_iter(get_socks())
    }

    fn set_socks(&self, proxy: String, username: String, password: String) {
        set_socks(proxy, username, password)
    }

    fn is_installed(&self) -> bool {
        is_installed()
    }

    fn get_supported_privacy_mode_impls(&self) -> String {
        serde_json::to_string(&crate::privacy_mode::get_supported_privacy_mode_impl())
            .unwrap_or_default()
    }

    fn is_root(&self) -> bool {
        is_root()
    }

    fn is_release(&self) -> bool {
        #[cfg(not(debug_assertions))]
        return true;
        #[cfg(debug_assertions)]
        return false;
    }

    fn is_share_rdp(&self) -> bool {
        is_share_rdp()
    }

    fn set_share_rdp(&self, _enable: bool) {
        set_share_rdp(_enable);
    }

    fn is_installed_lower_version(&self) -> bool {
        is_installed_lower_version()
    }

    fn closing(&mut self, x: i32, y: i32, w: i32, h: i32) {
        crate::server::input_service::fix_key_down_timeout_at_exit();
        LocalConfig::set_size(x, y, w, h);
    }

    fn get_size(&mut self) -> Value {
        let s = LocalConfig::get_size();
        let mut v = Vec::new();
        v.push(s.0);
        v.push(s.1);
        v.push(s.2);
        v.push(s.3);
        Value::from_iter(v)
    }

    fn get_mouse_time(&self) -> f64 {
        get_mouse_time()
    }

    fn check_mouse_time(&self) {
        check_mouse_time()
    }

    fn get_connect_status(&mut self) -> Value {
        let mut v = Value::array(0);
        let x = get_connect_status();
        v.push(x.status_num);
        v.push(x.key_confirmed);
        v.push(x.id);
        v
    }

    #[inline]
    fn get_peer_value(id: String, p: PeerConfig) -> Value {
        let values = vec![
            id,
            p.info.username.clone(),
            p.info.hostname.clone(),
            p.info.platform.clone(),
            p.options.get("alias").unwrap_or(&"".to_owned()).to_owned(),
        ];
        Value::from_iter(values)
    }

    fn get_peer(&self, id: String) -> Value {
        let c = get_peer(id.clone());
        Self::get_peer_value(id, c)
    }

    fn get_fav(&self) -> Value {
        Value::from_iter(get_fav())
    }

    fn store_fav(&self, fav: Value) {
        let mut tmp = vec![];
        fav.values().for_each(|v| {
            if let Some(v) = v.as_string() {
                if !v.is_empty() {
                    tmp.push(v);
                }
            }
        });
        store_fav(tmp);
    }

    fn get_recent_sessions(&mut self) -> Value {
        // to-do: limit number of recent sessions, and remove old peer file
        let peers: Vec<Value> = PeerConfig::peers(None)
            .drain(..)
            .map(|p| Self::get_peer_value(p.0, p.2))
            .collect();
        Value::from_iter(peers)
    }

    fn get_icon(&mut self) -> String {
        get_icon()
    }

    fn remove_peer(&mut self, id: String) {
        PeerConfig::remove(&id);
    }

    fn remove_discovered(&mut self, id: String) {
        remove_discovered(id);
    }

    fn send_wol(&mut self, id: String) {
        crate::lan::send_wol(id)
    }

    fn new_remote(&mut self, id: String, remote_type: String, force_relay: bool) {
        new_remote(id, remote_type, force_relay)
    }

    fn is_process_trusted(&mut self, _prompt: bool) -> bool {
        is_process_trusted(_prompt)
    }

    fn is_can_screen_recording(&mut self, _prompt: bool) -> bool {
        is_can_screen_recording(_prompt)
    }

    fn is_installed_daemon(&mut self, _prompt: bool) -> bool {
        is_installed_daemon(_prompt)
    }

    fn get_error(&mut self) -> String {
        get_error()
    }

    fn is_login_wayland(&mut self) -> bool {
        is_login_wayland()
    }

    fn current_is_wayland(&mut self) -> bool {
        current_is_wayland()
    }

    fn get_software_update_url(&self) -> String {
        crate::SOFTWARE_UPDATE_URL.lock().unwrap().clone()
    }

    fn get_new_version(&self) -> String {
        get_new_version()
    }

    fn get_version(&self) -> String {
        get_version()
    }

    fn get_fingerprint(&self) -> String {
        get_fingerprint()
    }

    fn get_app_name(&self) -> String {
        get_app_name()
    }

    fn get_software_ext(&self) -> String {
        #[cfg(windows)]
        let p = "exe";
        #[cfg(target_os = "macos")]
        let p = "dmg";
        #[cfg(target_os = "linux")]
        let p = "deb";
        p.to_owned()
    }

    fn get_software_store_path(&self) -> String {
        let mut p = std::env::temp_dir();
        let name = crate::SOFTWARE_UPDATE_URL
            .lock()
            .unwrap()
            .split("/")
            .last()
            .map(|x| x.to_owned())
            .unwrap_or(crate::get_app_name());
        p.push(name);
        format!("{}.{}", p.to_string_lossy(), self.get_software_ext())
    }

    fn create_shortcut(&self, _id: String) {
        #[cfg(windows)]
        create_shortcut(_id)
    }

    fn discover(&self) {
        std::thread::spawn(move || {
            allow_err!(crate::lan::discover());
        });
    }

    fn get_lan_peers(&self) -> String {
        // let peers = get_lan_peers()
        //     .into_iter()
        //     .map(|mut peer| {
        //         (
        //             peer.remove("id").unwrap_or_default(),
        //             peer.remove("username").unwrap_or_default(),
        //             peer.remove("hostname").unwrap_or_default(),
        //             peer.remove("platform").unwrap_or_default(),
        //         )
        //     })
        //     .collect::<Vec<(String, String, String, String)>>();
        serde_json::to_string(&get_lan_peers()).unwrap_or_default()
    }

    fn get_uuid(&self) -> String {
        get_uuid()
    }

    fn open_url(&self, url: String) {
        #[cfg(windows)]
        let p = "explorer";
        #[cfg(target_os = "macos")]
        let p = "open";
        #[cfg(target_os = "linux")]
        let p = if std::path::Path::new("/usr/bin/firefox").exists() {
            "firefox"
        } else {
            "xdg-open"
        };
        allow_err!(std::process::Command::new(p).arg(url).spawn());
    }

    fn change_id(&self, id: String) {
        reset_async_job_status();
        let old_id = self.get_id();
        change_id_shared(id, old_id);
    }

    fn http_request(&self, url: String, method: String, body: Option<String>, header: String) {
        http_request(url, method, body, header)
    }

    fn post_request(&self, url: String, body: String, header: String) {
        post_request(url, body, header)
    }

    fn is_ok_change_id(&self) -> bool {
        hbb_common::machine_uid::get().is_ok()
    }

    fn get_async_job_status(&self) -> String {
        get_async_job_status()
    }

    fn get_http_status(&self, url: String) -> Option<String> {
        get_async_http_status(url)
    }

    fn t(&self, name: String) -> String {
        crate::client::translate(name)
    }

    fn is_xfce(&self) -> bool {
        crate::platform::is_xfce()
    }

    fn get_api_server(&self) -> String {
        get_api_server()
    }

    fn has_hwcodec(&self) -> bool {
        has_hwcodec()
    }

    fn has_vram(&self) -> bool {
        has_vram()
    }

    fn get_langs(&self) -> String {
        get_langs()
    }

    fn video_save_directory(&self, root: bool) -> String {
        video_save_directory(root)
    }

    fn handle_relay_id(&self, id: String) -> String {
        handle_relay_id(&id).to_owned()
    }

    fn get_login_device_info(&self) -> String {
        get_login_device_info_json()
    }

    fn support_remove_wallpaper(&self) -> bool {
        support_remove_wallpaper()
    }

    fn has_valid_2fa(&self) -> bool {
        has_valid_2fa()
    }

    fn generate2fa(&self) -> String {
        generate2fa()
    }

    pub fn verify2fa(&self, code: String) -> bool {
        verify2fa(code)
    }

    fn verify_login(&self, raw: String, id: String) -> bool {
        crate::verify_login(&raw, &id)
    }

    fn generate_2fa_img_src(&self, data: String) -> String {
        let v = qrcode_generator::to_png_to_vec(data, qrcode_generator::QrCodeEcc::Low, 128)
            .unwrap_or_default();
        let s = hbb_common::sodiumoxide::base64::encode(
            v,
            hbb_common::sodiumoxide::base64::Variant::Original,
        );
        format!("data:image/png;base64,{s}")
    }

    pub fn check_hwcodec(&self) {
        check_hwcodec()
    }

    fn is_option_fixed(&self, key: String) -> bool {
        crate::ui_interface::is_option_fixed(&key)
    }

    fn get_builtin_option(&self, key: String) -> String {
        crate::ui_interface::get_builtin_option(&key)
    }

    fn is_remote_modify_enabled_by_control_permissions(&self) -> String {
        match crate::ui_interface::is_remote_modify_enabled_by_control_permissions() {
            Some(true) => "true",
            Some(false) => "false",
            None => "",
        }
        .to_string()
    }
}

impl sciter::EventHandler for UI {
    sciter::dispatch_script_call! {
        fn t(String);
        fn get_api_server();
        fn is_xfce();
        fn using_public_server();
        fn is_custom_client();
        fn is_outgoing_only();
        fn is_incoming_only();
        fn is_disable_settings();
        fn is_disable_account();
        fn is_disable_installation();
        fn is_disable_ab();
        fn get_id();
        fn temporary_password();
        fn update_temporary_password();
        fn set_permanent_password(String);
        fn is_local_permanent_password_set();
        fn is_permanent_password_set();
        fn get_remote_id();
        fn set_remote_id(String);
        fn closing(i32, i32, i32, i32);
        fn get_size();
        fn new_remote(String, String, bool);
        fn send_wol(String);
        fn remove_peer(String);
        fn remove_discovered(String);
        fn get_connect_status();
        fn get_mouse_time();
        fn check_mouse_time();
        fn get_recent_sessions();
        fn get_peer(String);
        fn get_fav();
        fn store_fav(Value);
        fn recent_sessions_updated();
        fn get_icon();
        fn install_me(String, String);
        fn is_installed();
        fn get_supported_privacy_mode_impls();
        fn is_root();
        fn is_release();
        fn set_socks(String, String, String);
        fn get_socks();
        fn is_share_rdp();
        fn set_share_rdp(bool);
        fn is_installed_lower_version();
        fn install_path();
        fn install_options();
        fn goto_install();
        fn is_process_trusted(bool);
        fn is_can_screen_recording(bool);
        fn is_installed_daemon(bool);
        fn get_error();
        fn is_login_wayland();
        fn current_is_wayland();
        fn get_options();
        fn get_option(String);
        fn get_local_option(String);
        fn set_local_option(String, String);
        fn get_peer_option(String, String);
        fn peer_has_password(String);
        fn forget_password(String);
        fn set_peer_option(String, String, String);
        fn get_license();
        fn test_if_valid_server(String, bool);
        fn get_sound_inputs();
        fn set_options(Value);
        fn set_option(String, String);
        fn get_software_update_url();
        fn get_new_version();
        fn get_version();
        fn get_fingerprint();
        fn update_me(String);
        fn show_run_without_install();
        fn run_without_install();
        fn get_app_name();
        fn get_software_store_path();
        fn get_software_ext();
        fn open_url(String);
        fn change_id(String);
        fn get_async_job_status();
        fn post_request(String, String, String);
        fn is_ok_change_id();
        fn create_shortcut(String);
        fn discover();
        fn get_lan_peers();
        fn get_uuid();
        fn has_hwcodec();
        fn has_vram();
        fn get_langs();
        fn video_save_directory(bool);
        fn handle_relay_id(String);
        fn get_login_device_info();
        fn support_remove_wallpaper();
        fn has_valid_2fa();
        fn generate2fa();
        fn generate_2fa_img_src(String);
        fn verify2fa(String);
        fn check_hwcodec();
        fn verify_login(String, String);
        fn is_option_fixed(String);
        fn get_builtin_option(String);
        fn is_remote_modify_enabled_by_control_permissions();
    }
}

impl sciter::host::HostHandler for UIHostHandler {
    fn on_graphics_critical_failure(&mut self) {
        log::error!("Critical rendering error: e.g. DirectX gfx driver error. Most probably bad gfx drivers.");
    }
}

#[cfg(not(target_os = "linux"))]
fn get_sound_inputs() -> Vec<String> {
    let mut out = Vec::new();
    use cpal::traits::{DeviceTrait, HostTrait};
    let host = cpal::default_host();
    if let Ok(devices) = host.devices() {
        for device in devices {
            if device.default_input_config().is_err() {
                continue;
            }
            if let Ok(name) = device.name() {
                out.push(name);
            }
        }
    }
    out
}

#[cfg(target_os = "linux")]
fn get_sound_inputs() -> Vec<String> {
    crate::platform::linux::get_pa_sources()
        .drain(..)
        .map(|x| x.1)
        .collect()
}

// sacrifice some memory
pub fn value_crash_workaround(values: &[Value]) -> Arc<Vec<Value>> {
    let persist = Arc::new(values.to_vec());
    STUPID_VALUES.lock().unwrap().push(persist.clone());
    persist
}

pub fn get_icon() -> String {
    // 128x128
    #[cfg(target_os = "macos")]
    // 128x128 on 160x160 canvas, then shrink to 128, mac looks better with padding
    {
        "data:image/png;base64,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".into()
    }
    #[cfg(not(target_os = "macos"))] // 128x128 no padding
    {
        "data:image/png;base64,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".into()
    }
}
