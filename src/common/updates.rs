use hbb_common::{allow_err, get_version_number, log, tokio};

/// Whether the start-up / daily version check against the RustDesk update API
/// is switched off via the `DISABLE_UPDATE_CHECK` environment variable.
///
/// Only `1`, `true` and `yes` (case-insensitive) disable the check; anything
/// else — including `0`, `false` and unset — keeps upstream behaviour (check
/// enabled).
fn update_check_disabled() -> bool {
    matches!(
        std::env::var("DISABLE_UPDATE_CHECK")
            .unwrap_or_default()
            .to_uppercase()
            .as_str(),
        "1" | "TRUE" | "YES"
    )
}

pub fn check_software_update() {
    if update_check_disabled() {
        log::info!("Update check disabled via DISABLE_UPDATE_CHECK");
        return;
    }
    const ONE_DAY_IN_SECONDS: u64 = 60 * 60 * 24;
    std::thread::spawn(move || loop {
        std::thread::spawn(move || allow_err!(check_software_update_()));
        std::thread::sleep(std::time::Duration::from_secs(ONE_DAY_IN_SECONDS));
    });
}

#[tokio::main(flavor = "current_thread")]
async fn check_software_update_() -> hbb_common::ResultType<()> {
    let (request, url) =
        hbb_common::version_check_request(hbb_common::VER_TYPE_RUSTDESK_SERVER.to_string());
    let latest_release_response = reqwest::Client::builder()
        .build()?
        .post(url)
        .json(&request)
        .send()
        .await?;

    let bytes = latest_release_response.bytes().await?;
    let resp: hbb_common::VersionCheckResponse = serde_json::from_slice(&bytes)?;
    let response_url = resp.url;
    let latest_release_version = response_url.rsplit('/').next().unwrap_or_default();
    if get_version_number(&latest_release_version) > get_version_number(crate::version::VERSION) {
        log::info!("new version is available: {}", latest_release_version);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    lazy_static::lazy_static! {
        static ref UPDATE_CHECK_TEST_MUTEX: Mutex<()> = Mutex::new(());
    }

    fn with_var<F>(value: &str, f: F)
    where
        F: FnOnce(),
    {
        let _guard = UPDATE_CHECK_TEST_MUTEX.lock().unwrap();
        std::env::set_var("DISABLE_UPDATE_CHECK", value);
        f();
        std::env::remove_var("DISABLE_UPDATE_CHECK");
    }

    #[test]
    fn update_check_disabled_recognizes_on_values() {
        for value in ["1", "true", "TRUE", "True", "yes", "YES", "Yes"] {
            with_var(value, || {
                assert!(update_check_disabled(), "{value:?} should disable the check");
            });
        }
    }

    #[test]
    fn update_check_disabled_keeps_check_on_for_off_values() {
        for value in ["0", "false", "FALSE", "no", "maybe"] {
            with_var(value, || {
                assert!(!update_check_disabled(), "{value:?} should not disable the check");
            });
        }
    }

    #[test]
    fn update_check_disabled_is_off_when_empty() {
        with_var("", || {
            assert!(!update_check_disabled(), "empty should not disable the check");
        });
    }

    #[test]
    fn update_check_disabled_is_off_when_unset() {
        let _guard = UPDATE_CHECK_TEST_MUTEX.lock().unwrap();
        std::env::remove_var("DISABLE_UPDATE_CHECK");
        assert!(!update_check_disabled());
    }
}
