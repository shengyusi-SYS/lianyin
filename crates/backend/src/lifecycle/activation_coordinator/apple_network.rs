//! iOS has no API that simply reads local-network authorization. Observe a
//! system Bonjour operation instead; application sharing remains a separate gate.
use std::{io, time::Duration};

use futures_util::StreamExt;
use lianyin_share::structs::bootstrap::{SetupPermissionKind, SetupPlatformPermissionStatus};

#[tracing::instrument(skip_all, fields(?kind))]
pub async fn request(kind: SetupPermissionKind) -> SetupPlatformPermissionStatus {
    if kind != SetupPermissionKind::LocalNetwork {
        // File import uses the system picker; media controls do not require
        // notification permission. Bluetooth authorization is not requested here.
        return SetupPlatformPermissionStatus::NotRequired;
    }

    if tokio::time::timeout(Duration::from_secs(10), wait_for_foreground())
        .await
        .is_err()
    {
        tracing::warn!("iOS application did not become active before checking local network permission");
        return SetupPlatformPermissionStatus::Unknown;
    }

    // async-dnssd 0.5.1 aborts its processing task without joining it when the
    // registration is dropped. Keep callbacks and timeout/drop on one thread:
    // no callback can run concurrently with release of its FFI context. The
    // blocking job owns the entire runtime, including the cooperative timeout,
    // even if the caller is cancelled; no native handle escapes it.
    match tokio::task::spawn_blocking(
        || match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(runtime) => runtime.block_on(probe_local_network()),
            Err(_) => {
                tracing::warn!(reason = "runtime_unavailable", "iOS permission probe unavailable");
                SetupPlatformPermissionStatus::Unknown
            }
        },
    )
    .await
    {
        Ok(status) => status,
        Err(_) => {
            tracing::warn!(reason = "probe_task_failed", "iOS permission probe unavailable");
            SetupPlatformPermissionStatus::Unknown
        }
    }
}

async fn wait_for_foreground() {
    use objc2::MainThreadMarker;
    use objc2_ui_kit::{UIApplication, UIApplicationState};

    loop {
        let (active_tx, active_rx) = tokio::sync::oneshot::channel();
        dispatch2::DispatchQueue::main().exec_async(move || {
            let active = MainThreadMarker::new().is_some_and(|main| {
                UIApplication::sharedApplication(main).applicationState() == UIApplicationState::Active
            });
            let _ = active_tx.send(active);
        });
        if active_rx.await == Ok(true) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn probe_local_network() -> SetupPlatformPermissionStatus {
    // Registration alone can succeed with local-network access denied. Require
    // the system browser to observe this request's own random service as well.
    // Use a real, ephemeral loopback port so Bonjour performs an actual service
    // publication. The temporary listener accepts no connections and is not
    // reachable from peers. The service has a random instance name and no
    // application identity TXT data; Bonjour still advertises the host name.
    // The private service type must match NSBonjourServices in the plist.
    let name = uuid::Uuid::new_v4().to_string();
    let operation = async {
        let mut browser = async_dnssd::browse_extended(
            "_lianyin-perm._tcp",
            async_dnssd::BrowseData {
                domain: Some("local."),
                ..Default::default()
            },
        );
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let (registration, registered) = async_dnssd::register_extended(
            "_lianyin-perm._tcp",
            listener.local_addr()?.port(),
            async_dnssd::RegisterData {
                name: Some(&name),
                domain: Some("local."),
                ..Default::default()
            },
        )?
        .await?;
        loop {
            let found = browser
                .next()
                .await
                .ok_or_else(|| io::Error::other("Bonjour permission browser ended"))??;
            if found.service_name == registered.name && found.flags.contains(async_dnssd::BrowsedFlags::ADD) {
                break;
            }
        }
        drop(browser);
        drop(registration);
        drop(listener);
        Ok::<_, io::Error>(())
    };
    let status = match tokio::time::timeout(Duration::from_secs(30), operation).await {
        Ok(Ok(())) => SetupPlatformPermissionStatus::Granted,
        Ok(Err(error)) => {
            // kDNSServiceErr_PolicyDenied is not named by async-dnssd 0.5.1.
            // Other failures (including no network) do not prove user denial.
            if matches!(
                error
                    .get_ref()
                    .and_then(|error| error.downcast_ref::<async_dnssd::Error>()),
                Some(async_dnssd::Error::UnknownError(-65570))
            ) {
                SetupPlatformPermissionStatus::Denied
            } else {
                tracing::warn!(error_kind = ?error.kind(), error = %error, "iOS Bonjour permission operation failed");
                SetupPlatformPermissionStatus::Unknown
            }
        }
        Err(_) => {
            tracing::warn!(reason = "timeout", "iOS Bonjour permission operation timed out");
            SetupPlatformPermissionStatus::Unknown
        }
    };
    tracing::info!(?status, "iOS local-network permission operation completed");
    status
}

pub(super) fn open_application_settings() {
    use objc2::MainThreadMarker;
    use objc2_foundation::{NSDictionary, NSURL};
    use objc2_ui_kit::{UIApplication, UIApplicationOpenSettingsURLString};

    dispatch2::DispatchQueue::main().exec_async(|| {
        let Some(main) = MainThreadMarker::new() else { return };
        let Some(url) = NSURL::URLWithString(unsafe { UIApplicationOpenSettingsURLString }) else {
            return;
        };
        let application = UIApplication::sharedApplication(main);
        unsafe { application.openURL_options_completionHandler(&url, &NSDictionary::new(), None) };
    });
}
