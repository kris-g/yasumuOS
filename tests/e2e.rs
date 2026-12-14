use yasumu::daemon::{run_daemon, DaemonConfig};
use yasumu::ipc::{send_ipc_request, IpcRequest, IpcResponse};
use yasumu::launcher::run_launcher;
use yasumu::state::LockStatus;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread;
use std::time::Duration;

fn free_local_port() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap()
}

fn raw_http_request(addr: SocketAddr, method: &str, path: &str, body: Option<&str>) -> (u16, String, String) {
    let mut stream = TcpStream::connect(addr).expect("connect to portal HTTP");
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let req = if let Some(b) = body {
        format!(
            "{} {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            method,
            path,
            addr,
            b.len(),
            b
        )
    } else {
        format!(
            "{} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            method, path, addr
        )
    };
    stream.write_all(req.as_bytes()).unwrap();
    let mut resp = String::new();
    stream.read_to_string(&mut resp).unwrap();

    let (headers, body_part) = resp.split_once("\r\n\r\n").unwrap_or((&resp, ""));
    let status_line = headers.lines().next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    (status_code, headers.to_string(), body_part.to_string())
}

#[test]
fn test_e2e_portal_api_and_headless_sdl2_launcher_screenshots() {
    std::env::set_var("SDL_VIDEODRIVER", "dummy");
    std::env::set_var("SDL_AUDIODRIVER", "dummy");
    // 2026-11-18 15:00:00 UTC (Wednesday)
    std::env::set_var("MOCK_TIME", "1795014000");

    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("parental");
    let roms_dir = tmp.path().join("ROMS");
    let gba_dir = roms_dir.join("GBA");
    let imgs_dir = gba_dir.join("Imgs");
    let snes_dir = roms_dir.join("SNES");
    fs::create_dir_all(&imgs_dir).unwrap();
    fs::create_dir_all(&snes_dir).unwrap();

    // Create sample ROMs and a real 64x64 PNG box art
    fs::write(gba_dir.join("Pokemon Emerald (USA).gba"), b"gba-rom").unwrap();
    fs::write(snes_dir.join("Super Mario World (USA) [!].sfc"), b"snes-rom").unwrap();

    let mut box_img = image::RgbaImage::new(64, 64);
    for (x, y, px) in box_img.enumerate_pixels_mut() {
        *px = image::Rgba([(x * 4) as u8, 180, (y * 4) as u8, 255]);
    }
    box_img
        .save(imgs_dir.join("Pokemon Emerald (USA).png"))
        .unwrap();

    let socket_path = data_dir.join("quos.sock");
    let portal_addr = free_local_port();
    let udp_addr = free_local_port();

    let cfg = DaemonConfig {
        data_dir: data_dir.clone(),
        socket_path: socket_path.clone(),
        rom_roots: vec![roms_dir.clone()],
        catalogue_roots: vec![],
        retroarch_udp: udp_addr,
        portal_bind: portal_addr,
        dev_mode: true,
        scan_proc_for_retroarch: false,
        start_portal_on_boot: false,
    };

    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_clone = stop_flag.clone();
    let daemon_thread = thread::spawn(move || {
        run_daemon(cfg, Some(stop_clone)).unwrap();
    });

    // Wait for daemon Unix socket to appear
    for _ in 0..50 {
        if socket_path.exists() {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert!(socket_path.exists(), "daemon socket should be created");

    // 1. Start first-boot Parent Portal via IPC
    let resp = send_ipc_request(&socket_path, &IpcRequest::StartPortalFirstBoot).unwrap();
    assert!(matches!(resp, IpcResponse::Ok { .. }));

    // Wait a moment for the portal HTTP thread to bind
    thread::sleep(Duration::from_millis(50));

    // 2. Verify captive-portal redirect (302 Found) on /generate_204 and /hotspot-detect.html
    let (code_204, hdrs_204, _) = raw_http_request(portal_addr, "GET", "/generate_204", None);
    assert_eq!(code_204, 302);
    assert!(hdrs_204.to_ascii_lowercase().contains("location: http://"));

    // 3. Verify GET / serves the self-contained single-file Parent Portal HTML
    let (code_html, _, html_body) = raw_http_request(portal_addr, "GET", "/", None);
    assert_eq!(code_html, 200);
    assert!(html_body.contains("YASUMU"));

    // 4. Sync time, set PIN to "1234", allowlist both games, and set custom schedule via HTTP REST API
    let (code_sync, _, _) = raw_http_request(
        portal_addr,
        "POST",
        "/api/sync-time",
        Some(r#"{"timestamp_ms":1795014000000,"timezone":"UTC"}"#),
    );
    assert_eq!(code_sync, 200);

    let (code_pin, _, _) = raw_http_request(
        portal_addr,
        "POST",
        "/api/pin",
        Some(r#"{"pin":"1234"}"#),
    );
    assert_eq!(code_pin, 200);

    let (code_games, _, _) = raw_http_request(
        portal_addr,
        "POST",
        "/api/games",
        Some(
            r#"{"games":[
                {"id":"GBA/Pokemon Emerald (USA).gba","allowed":true,"custom_title":"Pokemon Emerald","core_override":null},
                {"id":"SNES/Super Mario World (USA) [!].sfc","allowed":true,"custom_title":null,"core_override":null}
            ]}"#,
        ),
    );
    assert_eq!(code_games, 200);

    // Close portal so launcher starts on main game list screen
    let _ = send_ipc_request(&socket_path, &IpcRequest::StopPortal).unwrap();

    // 5. Run headless SDL2 launcher with a deterministic UI script that captures screenshots of:
    //    - Main Split-Pane Game List
    //    - PIN Tumbler screen (entering PIN 1-2-3-4)
    //    - Dual-QR Parent Portal screen
    let shot_main = tmp.path().join("shot_1_main.png");
    let shot_pin = tmp.path().join("shot_2_pin.png");
    let shot_qr = tmp.path().join("shot_3_qr.png");
    let script_path = tmp.path().join("ui_test.script");

    let script_content = format!(
        "SCREENSHOT {}\n\
         PRESS DOWN\n\
         PRESS SELECT\n\
         PRESS UP\n\
         PRESS RIGHT\n\
         PRESS UP\n\
         PRESS UP\n\
         PRESS RIGHT\n\
         PRESS UP\n\
         PRESS UP\n\
         PRESS UP\n\
         PRESS RIGHT\n\
         PRESS UP\n\
         PRESS UP\n\
         PRESS UP\n\
         PRESS UP\n\
         SCREENSHOT {}\n\
         PRESS CONFIRM\n\
         SCREENSHOT {}\n\
         PRESS BACK\n",
        shot_main.display(),
        shot_pin.display(),
        shot_qr.display()
    );
    fs::write(&script_path, script_content).unwrap();

    run_launcher(socket_path.clone(), None, Some(script_path)).unwrap();

    for shot in [&shot_main, &shot_pin, &shot_qr] {
        assert!(shot.is_file(), "screenshot {} should exist", shot.display());
        let img = image::open(shot).unwrap().to_rgba8();
        assert_eq!(img.dimensions(), (640, 480));
        // Verify non-blank rendering (multiple distinct colors present)
        let first_px = *img.get_pixel(0, 0);
        let has_contrast = img.pixels().any(|p| *p != first_px);
        assert!(
            has_contrast,
            "screenshot {} should have rendered UI content",
            shot.display()
        );
    }

    // 6. Test Quota Reached lock screen screenshot via `--dump-frame`
    let mut dummy_game = std::process::Command::new("sleep")
        .arg("10")
        .spawn()
        .unwrap();
    let _ = send_ipc_request(
        &socket_path,
        &IpcRequest::NotifyGamePid {
            pid: Some(dummy_game.id()),
        },
    )
    .unwrap();
    let _ = send_ipc_request(
        &socket_path,
        &IpcRequest::DevAdvanceTime {
            wall_delta_sec: 60 * 60,
            monotonic_delta_sec: 60 * 60,
        },
    )
    .unwrap();
    let _ = dummy_game.wait();
    let _ = send_ipc_request(&socket_path, &IpcRequest::NotifyGamePid { pid: None }).unwrap();

    if let IpcResponse::Status { status } =
        send_ipc_request(&socket_path, &IpcRequest::GetStatus).unwrap()
    {
        assert_eq!(status.lock_status, LockStatus::QuotaReached);
    } else {
        panic!("expected Status response");
    }

    let shot_locked = tmp.path().join("shot_4_locked.png");
    run_launcher(socket_path.clone(), Some(shot_locked.clone()), None).unwrap();
    assert!(shot_locked.is_file());

    stop_flag.store(true, Ordering::Relaxed);
    daemon_thread.join().unwrap();
}

#[test]
fn test_e2e_portal_ota_update_check_and_install_flow() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let tmp = tempfile::tempdir().unwrap();

    // Build a valid mock yasumuOS-installer.tar.gz + SHA256SUMS
    let stage = tmp.path().join("stage/yasumuOS-installer");
    fs::create_dir_all(&stage).unwrap();
    let fake_bin = stage.join("yasumu");
    fs::write(&fake_bin, "#!/bin/sh\necho 'yasumu 9.9.9'\n").unwrap();
    fs::set_permissions(&fake_bin, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(stage.join("install.sh"), "#!/bin/sh\nexit 0\n").unwrap();

    let tar_path = tmp.path().join("yasumuOS-installer.tar.gz");
    let tar_st = Command::new("tar")
        .args([
            "-C",
            tmp.path().join("stage").to_string_lossy().as_ref(),
            "-czf",
            tar_path.to_string_lossy().as_ref(),
            "yasumuOS-installer",
        ])
        .status()
        .unwrap();
    assert!(tar_st.success());
    let tar_bytes = fs::read(&tar_path).unwrap();
    let tar_sha = yasumu::updater::sha256_file_hex(&tar_path).unwrap();
    let sums_bytes = format!("{}  yasumuOS-installer.tar.gz\n", tar_sha).into_bytes();

    // Mock GitHub Releases HTTP server
    let mock_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mock_addr = mock_listener.local_addr().unwrap();
    let release_json = format!(
        r#"{{
            "tag_name": "v9.9.9",
            "html_url": "https://github.com/t0mg/yasumuOS/releases/tag/v9.9.9",
            "draft": false,
            "prerelease": false,
            "assets": [
                {{"name": "yasumuOS-installer.tar.gz", "browser_download_url": "http://{}/yasumuOS-installer.tar.gz"}},
                {{"name": "SHA256SUMS", "browser_download_url": "http://{}/SHA256SUMS"}}
            ]
        }}"#,
        mock_addr, mock_addr
    )
    .into_bytes();

    let mock_srv = thread::spawn(move || {
        for _ in 0..3 {
            let (mut stream, _) = mock_listener.accept().unwrap();
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let path = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");
            let body: Option<&[u8]> = match path {
                "/latest" => Some(&release_json),
                "/SHA256SUMS" => Some(&sums_bytes),
                "/yasumuOS-installer.tar.gz" => Some(&tar_bytes),
                _ => None,
            };
            if let Some(b) = body {
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    b.len()
                );
                let _ = stream.write_all(hdr.as_bytes());
                let _ = stream.write_all(b);
            } else {
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        }
    });

    std::env::set_var("YASUMU_UPDATE_API_URL", format!("http://{}/latest", mock_addr));

    let data_dir = tmp.path().join("data");
    let socket_path = data_dir.join("yasumu.sock");
    let portal_addr = free_local_port();
    let udp_addr = free_local_port();

    let cfg = DaemonConfig {
        data_dir: data_dir.clone(),
        socket_path: socket_path.clone(),
        rom_roots: vec![tmp.path().join("ROMS")],
        catalogue_roots: vec![],
        retroarch_udp: udp_addr,
        portal_bind: portal_addr,
        dev_mode: true,
        scan_proc_for_retroarch: false,
        start_portal_on_boot: true,
    };

    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_clone = stop_flag.clone();
    let daemon_thread = thread::spawn(move || {
        run_daemon(cfg, Some(stop_clone)).unwrap();
    });

    for _ in 0..50 {
        if socket_path.exists() {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    thread::sleep(Duration::from_millis(50));

    // 0. Enable debug logging and verify updater writes detailed entries immediately
    let (code_log, _, _) =
        raw_http_request(portal_addr, "POST", "/api/logging", Some(r#"{"enabled":true}"#));
    assert_eq!(code_log, 200);

    // 1. Check for update
    let (code_chk, _, body_chk) = raw_http_request(portal_addr, "GET", "/api/update/check", None);
    assert_eq!(code_chk, 200, "check body: {}", body_chk);
    let chk: yasumu::updater::UpdateCheckResponse = serde_json::from_str(&body_chk).unwrap();
    assert!(chk.update_available);
    assert_eq!(chk.latest_version.as_deref(), Some("v9.9.9"));
    assert_eq!(
        chk.release_url.as_deref(),
        Some("https://github.com/t0mg/yasumuOS/releases/tag/v9.9.9")
    );

    // 2. Trigger install
    let (code_inst, _, body_inst) =
        raw_http_request(portal_addr, "POST", "/api/update/install", None);
    assert_eq!(code_inst, 200, "install body: {}", body_inst);

    // 3. Poll status until rebooting (dev mode skips actual install.sh and OS reboot)
    let mut final_stage = yasumu::updater::UpdateStage::Idle;
    for _ in 0..80 {
        let (code_st, _, body_st) =
            raw_http_request(portal_addr, "GET", "/api/update/status", None);
        assert_eq!(code_st, 200);
        let st: yasumu::updater::UpdateStatusResponse = serde_json::from_str(&body_st).unwrap();
        final_stage = st.stage;
        assert_ne!(
            st.stage,
            yasumu::updater::UpdateStage::Failed,
            "update failed unexpectedly: {:?}",
            st.error
        );
        if st.stage == yasumu::updater::UpdateStage::Rebooting {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(final_stage, yasumu::updater::UpdateStage::Rebooting);

    // 4. Reject concurrent install while active/rebooting
    let (code_dup, _, _) = raw_http_request(portal_addr, "POST", "/api/update/install", None);
    assert_eq!(code_dup, 409);

    // 5. Verify debug log captured check, download, SHA-256 verification, and sanity check
    let updater_log = fs::read_to_string(data_dir.join("updater.log")).unwrap();
    assert!(updater_log.contains("update available:"), "log: {}", updater_log);
    assert!(updater_log.contains("SHA-256 verified OK"), "log: {}", updater_log);
    assert!(updater_log.contains("binary sanity check OK"), "log: {}", updater_log);

    std::env::remove_var("YASUMU_UPDATE_API_URL");
    mock_srv.join().unwrap();
    stop_flag.store(true, Ordering::Relaxed);
    daemon_thread.join().unwrap();
}

#[test]
fn test_e2e_portal_cover_view_and_delete() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let roms_dir = tmp.path().join("ROMS");
    let gba_dir = roms_dir.join("GBA");
    let imgs_dir = gba_dir.join("Imgs");
    fs::create_dir_all(&imgs_dir).unwrap();

    fs::write(gba_dir.join("Pokemon Emerald (USA).gba"), b"gba-rom").unwrap();
    let cover_path = imgs_dir.join("Pokemon Emerald (USA).png");
    let mut box_img = image::RgbaImage::new(16, 16);
    for px in box_img.pixels_mut() {
        *px = image::Rgba([255, 102, 0, 255]);
    }
    box_img.save(&cover_path).unwrap();

    let socket_path = data_dir.join("yasumu.sock");
    let portal_addr = free_local_port();
    let udp_addr = free_local_port();

    let cfg = DaemonConfig {
        data_dir: data_dir.clone(),
        socket_path: socket_path.clone(),
        rom_roots: vec![roms_dir.clone()],
        catalogue_roots: vec![],
        retroarch_udp: udp_addr,
        portal_bind: portal_addr,
        dev_mode: true,
        scan_proc_for_retroarch: false,
        start_portal_on_boot: true,
    };

    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_clone = stop_flag.clone();
    let daemon_thread = thread::spawn(move || {
        run_daemon(cfg, Some(stop_clone)).unwrap();
    });

    for _ in 0..50 {
        if socket_path.exists() {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    thread::sleep(Duration::from_millis(50));

    let cover_url = "/api/cover?id=GBA%2FPokemon%20Emerald%20(USA).gba";

    // 1. GET /api/cover returns PNG bytes
    let mut stream = TcpStream::connect(portal_addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    write!(
        stream,
        "GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        cover_url, portal_addr
    )
    .unwrap();
    let mut raw_resp = Vec::new();
    stream.read_to_end(&mut raw_resp).unwrap();
    let split_pos = raw_resp
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP header separator");
    let hdr_str = String::from_utf8_lossy(&raw_resp[..split_pos]);
    let png_body = &raw_resp[split_pos + 4..];
    assert!(hdr_str.starts_with("HTTP/1.1 200"), "hdr: {}", hdr_str);
    assert!(
        hdr_str.to_ascii_lowercase().contains("image/png"),
        "hdr: {}",
        hdr_str
    );
    assert!(png_body.starts_with(b"\x89PNG\r\n\x1a\n"));

    // 2. DELETE /api/cover removes file and returns box_art_path: null
    let (code_del, _, body_del) = raw_http_request(portal_addr, "DELETE", cover_url, None);
    assert_eq!(code_del, 200, "body: {}", body_del);
    let parsed_del: serde_json::Value = serde_json::from_str(&body_del).unwrap();
    assert_eq!(parsed_del["ok"], serde_json::json!(true));
    assert!(parsed_del["box_art_path"].is_null());
    assert!(!cover_path.exists(), "cover file should be deleted on disk");

    // 3. Subsequent GET and DELETE return 404
    let (code_get_after, _, _) = raw_http_request(portal_addr, "GET", cover_url, None);
    assert_eq!(code_get_after, 404);
    let (code_del_after, _, _) = raw_http_request(portal_addr, "DELETE", cover_url, None);
    assert_eq!(code_del_after, 404);

    stop_flag.store(true, Ordering::Relaxed);
    daemon_thread.join().unwrap();
}
