pub mod capture;
pub mod events;
pub mod sampler;
pub mod secrets;
pub mod system;

#[cfg(test)]
mod tests {
    //! Run on GitHub's macOS build machine (`cargo test -p nifty-hub-workforce`).

    #[test]
    fn keychain_round_trip() {
        super::secrets::save_token("wfd_ci_test_token").unwrap();
        assert_eq!(super::secrets::load_token().as_deref(), Some("wfd_ci_test_token"));
        super::secrets::delete_token();
        assert_eq!(super::secrets::load_token(), None);
    }

    #[test]
    fn queue_key_is_reused() {
        let p = std::env::temp_dir().join("unused.key");
        super::secrets::delete_queue_key();
        let (k1, fresh1) = super::secrets::load_or_create_key(&p).unwrap();
        let (k2, fresh2) = super::secrets::load_or_create_key(&p).unwrap();
        assert!(fresh1 && !fresh2);
        assert_eq!(k1, k2);
        super::secrets::delete_queue_key();
    }

    #[test]
    fn os_details() {
        assert!(super::system::os_version().starts_with("macOS"));
        assert!(!super::system::computer_name().is_empty());
        assert!(super::system::data_dir().ends_with("ai.niftyhub.workforce"));
    }

    #[test]
    fn sampler_runs() {
        let mut s = super::sampler::Sampler::new();
        let _ = s.sample(false);
        let _ = super::sampler::idle_seconds();
        let _ = super::sampler::is_locked();
    }

    #[test]
    fn screenshot_when_permitted() {
        if !super::capture::has_permission() {
            println!("no Screen Recording permission on this machine; skipping capture");
            return;
        }
        let img = super::capture::capture_cursor_monitor().unwrap();
        assert_eq!(&img.jpeg[..2], &[0xFF, 0xD8]);
        assert!(img.width <= 1600);
    }
}
