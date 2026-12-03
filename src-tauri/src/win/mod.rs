pub mod capture;
pub mod events;
pub mod sampler;
pub mod secrets;
pub mod system;
pub mod uia;

#[cfg(test)]
mod tests {
    //! Run on the Windows build machine in CI (`cargo test -p nifty-hub-workforce`).

    #[test]
    fn dpapi_round_trip() {
        let sealed = super::secrets::protect(b"queue key").unwrap();
        assert_ne!(sealed, b"queue key");
        assert_eq!(super::secrets::unprotect(&sealed).unwrap(), b"queue key");
    }

    #[test]
    fn credential_manager_round_trip() {
        super::secrets::save_token("wfd_ci_test_token").unwrap();
        assert_eq!(super::secrets::load_token().as_deref(), Some("wfd_ci_test_token"));
        super::secrets::delete_token();
        assert_eq!(super::secrets::load_token(), None);
    }

    #[test]
    fn queue_key_is_reused() {
        let dir = std::env::temp_dir().join(format!("nhw-key-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("queue.key");
        let (k1, fresh1) = super::secrets::load_or_create_key(&p).unwrap();
        let (k2, fresh2) = super::secrets::load_or_create_key(&p).unwrap();
        assert!(fresh1 && !fresh2);
        assert_eq!(k1, k2);
        assert!(!std::fs::read(&p).unwrap().windows(32).any(|w| w == k1), "key is never stored in plain text");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn app_name_from_version_resource() {
        let n = super::sampler::file_description(r"C:\Windows\System32\notepad.exe");
        assert!(n.map(|s| !s.is_empty()).unwrap_or(false));
    }

    #[test]
    fn os_version_is_readable() {
        let v = super::system::os_version();
        assert!(v.starts_with("Windows"), "{v}");
    }

    #[test]
    fn sampler_runs() {
        let mut s = super::sampler::Sampler::new();
        let _ = s.sample(false);
        let _ = super::sampler::idle_seconds();
    }

    #[test]
    fn screenshot_is_a_small_jpeg() {
        // CI machines normally have a desktop; skip quietly if this one doesn't.
        match super::capture::capture_cursor_monitor() {
            Ok(img) => {
                assert_eq!(&img.jpeg[..2], &[0xFF, 0xD8]);
                assert!(img.width <= 1600 && img.width > 0);
                assert!(img.jpeg.len() <= 4 * 1024 * 1024);
                println!("captured {}x{} in {} KB", img.width, img.height, img.jpeg.len() / 1024);
            }
            Err(e) => println!("no desktop to capture on this machine: {e}"),
        }
    }
}
