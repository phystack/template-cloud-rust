// Cloud App entrypoint (Rust).
//
// Connects to PhyHub via `phystack-hub-client` (automatic JWT token exchange and
// proactive refresh), hydrates all active Cloud twins across every tenant, reacts
// to live twin lifecycle updates (`on_cloud_twin_created`, `on_cloud_twin_updated`,
// `on_cloud_twin_deleted`), and emits analytics via `SignalsService`.
//
// Resilience contract: persist each twin's operator settings to your own store on
// every update and operate from that store so a transient PhyHub outage does not
// lose configuration state.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use phystack_hub_client::{
    CloudAppConnectionParams, CloudTwinResponse, InitSignalPayload, PhyHubClient,
    PhyHubClientParams, SignalsService, TrackEvent,
};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinHandle;
use tracing::{info, warn};

const DEFAULT_CORE_API_URL: &str = "http://localhost:14080";
const DEFAULT_PHYHUB_URL: &str = "http://localhost:14400";
const DEFAULT_REGION: &str = "DEV";
const DEFAULT_FREQUENCY_MS: u64 = 2_000;
const MIN_FREQUENCY_MS: u64 = 100;
const DEFAULT_PLACEHOLDER_ID: &str = "XXXXXXXXXXXXXXXXXXXXXXXX";

#[derive(Debug, Clone)]
struct CloudAppConfig {
    connection: CloudAppConnectionParams,
    data_residency: String,
    environment: String,
}

impl CloudAppConfig {
    fn from_env() -> Result<Self> {
        let app_registration_id =
            read_env_with_fallback("PHYSTACK_APP_REGISTRATION_ID", Some("APP_ID"))
                .context("PHYSTACK_APP_REGISTRATION_ID (or APP_ID) required")?;
        let app_secret = read_env_with_fallback("PHYSTACK_APP_SECRET", Some("APP_SECRET"))
            .context("PHYSTACK_APP_SECRET (or APP_SECRET) required")?;
        let core_api_url = read_env_with_fallback("PHYSTACK_CORE_API_URL", None)
            .unwrap_or_else(|| DEFAULT_CORE_API_URL.to_owned());
        let phyhub_url = read_env_with_fallback("PHYSTACK_PHYHUB_URL", Some("PHYHUB_URL"))
            .unwrap_or_else(|| DEFAULT_PHYHUB_URL.to_owned());
        let raw_region = read_env_with_fallback("PHYSTACK_REGION", None)
            .unwrap_or_else(|| DEFAULT_REGION.to_owned());
        let data_residency = normalize_data_residency(&raw_region);
        let environment = raw_region.to_ascii_lowercase();

        Ok(Self {
            connection: CloudAppConnectionParams {
                app_registration_id,
                app_secret,
                core_api_url,
                phyhub_url,
                refresh_lead_secs: Some(60),
            },
            data_residency,
            environment,
        })
    }
}

fn read_env_with_fallback(primary: &str, fallback: Option<&str>) -> Option<String> {
    std::env::var(primary)
        .ok()
        .or_else(|| fallback.and_then(|key| std::env::var(key).ok()))
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn normalize_data_residency(raw_region: &str) -> String {
    match raw_region.trim().to_ascii_uppercase().as_str() {
        "EU" | "US" | "UAE" | "AU" | "IN" | "QA" | "DEV" => raw_region.trim().to_ascii_uppercase(),
        _ => "DEV".to_owned(),
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AppSettings {
    #[serde(default = "default_event_names")]
    event_names: Vec<String>,
    #[serde(default = "default_frequency_ms")]
    frequency_ms: u64,
}

fn default_event_names() -> Vec<String> {
    vec!["PAGE_VIEW".to_owned(), "CLICK_EVENT".to_owned()]
}

const fn default_frequency_ms() -> u64 {
    DEFAULT_FREQUENCY_MS
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            event_names: default_event_names(),
            frequency_ms: default_frequency_ms(),
        }
    }
}

fn parse_twin_settings(twin: &CloudTwinResponse) -> AppSettings {
    let raw_settings = twin
        .properties
        .desired
        .get("settings")
        .cloned()
        .unwrap_or(Value::Null);
    let mut parsed_settings: AppSettings = serde_json::from_value(raw_settings).unwrap_or_default();
    parsed_settings.frequency_ms = parsed_settings.frequency_ms.max(MIN_FREQUENCY_MS);
    parsed_settings.event_names = parsed_settings
        .event_names
        .into_iter()
        .map(|raw_name| normalize_signal_event_type(&raw_name))
        .filter(|normalized_name| !normalized_name.is_empty())
        .collect();
    if parsed_settings.event_names.is_empty() {
        parsed_settings.event_names = default_event_names();
    }
    parsed_settings
}

/// Normalize operator-entered event names to match PhyStack Signals validation
/// (`[A-Z0-9_]{5,60}`).
fn normalize_signal_event_type(raw_event_name: &str) -> String {
    let mut normalized: String = raw_event_name
        .trim()
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    if normalized.len() < 5 {
        normalized = format!("CLOUD_{normalized}");
    }
    normalized.truncate(60);
    normalized
}

fn build_cloud_init_signal_payload(
    twin: &CloudTwinResponse,
    config: &CloudAppConfig,
) -> InitSignalPayload {
    let desired_properties = &twin.properties.desired;
    let tenant_id = desired_properties
        .get("tenantId")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| twin.tenant_id.clone());
    let space_id = desired_properties
        .get("spaceId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let installation_id = desired_properties
        .get("installationId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let app_id = desired_properties
        .get("appRegistrationId")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_PLACEHOLDER_ID)
        .to_owned();
    let app_version = desired_properties
        .get("appVersion")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_PLACEHOLDER_ID)
        .to_owned();

    InitSignalPayload {
        tenant_id,
        environment: config.environment.clone(),
        data_residency: config.data_residency.clone(),
        country: "SE".to_owned(),
        space_id,
        app_id,
        app_version,
        installation_id,
        installation_version: DEFAULT_PLACEHOLDER_ID.to_owned(),
        device_id: (!twin.device_id.is_empty()).then(|| twin.device_id.clone()),
        ..Default::default()
    }
}

struct ActiveCloudTwin {
    signals: Option<Arc<SignalsService>>,
    ticker_handle: JoinHandle<()>,
}

impl ActiveCloudTwin {
    fn stop(self) {
        self.ticker_handle.abort();
        if let Some(signals_service) = self.signals {
            signals_service.dispose();
        }
    }
}

async fn upsert_cloud_twin(
    active_twins: &mut HashMap<String, ActiveCloudTwin>,
    client: &PhyHubClient,
    config: &CloudAppConfig,
    twin: CloudTwinResponse,
    reason: &str,
) {
    let twin_id = twin.id.clone();
    let settings = parse_twin_settings(&twin);
    info!(
        twin_id = %twin_id,
        tenant_id = %twin.tenant_id,
        reason = %reason,
        ?settings,
        "Applying Cloud twin settings"
    );

    if let Some(previous_twin) = active_twins.remove(&twin_id) {
        previous_twin.stop();
    }

    let init_payload = build_cloud_init_signal_payload(&twin, config);
    let signals_service = match client.initialize_signals(Some(init_payload)).await {
        Ok(initialized_signals) => Some(initialized_signals),
        Err(signals_error) => {
            warn!(
                twin_id = %twin_id,
                error = %signals_error,
                "Failed to initialize SignalsService for Cloud twin; skipping signal emission until next update"
            );
            None
        }
    };

    let ticker_signals = signals_service.clone();
    let ticker_twin_id = twin_id.clone();
    let ticker_settings = settings.clone();
    let ticker_handle = tokio::spawn(async move {
        let mut next_event_index: usize = 0;
        loop {
            tokio::time::sleep(Duration::from_millis(ticker_settings.frequency_ms)).await;
            let event_name =
                &ticker_settings.event_names[next_event_index % ticker_settings.event_names.len()];
            next_event_index = next_event_index.wrapping_add(1);

            if let Some(ref signals) = ticker_signals {
                if let Err(emit_error) = signals
                    .send_custom_event(TrackEvent {
                        event_type: event_name.clone(),
                        interaction: false,
                        int1: Some(next_event_index as i64),
                        str1: Some("cloud-app-template".to_owned()),
                        ..Default::default()
                    })
                    .await
                {
                    warn!(
                        twin_id = %ticker_twin_id,
                        event_type = %event_name,
                        error = %emit_error,
                        "Failed to emit cloud signal event"
                    );
                } else {
                    info!(
                        twin_id = %ticker_twin_id,
                        event_type = %event_name,
                        sequence = next_event_index,
                        "Emitted cloud signal event"
                    );
                }
            }
        }
    });

    active_twins.insert(
        twin_id,
        ActiveCloudTwin {
            signals: signals_service,
            ticker_handle,
        },
    );
}

fn remove_cloud_twin(
    active_twins: &mut HashMap<String, ActiveCloudTwin>,
    twin_id: &str,
    reason: &str,
) {
    if let Some(existing_twin) = active_twins.remove(twin_id) {
        existing_twin.stop();
        info!(
            twin_id = %twin_id,
            reason = %reason,
            remaining = active_twins.len(),
            "Removed Cloud twin"
        );
    }
}

async fn wait_for_shutdown_signal() {
    let ctrl_c_future = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate_future = async {
        if let Ok(mut terminate_stream) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            terminate_stream.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate_future = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c_future => info!("Received SIGINT; shutting down"),
        () = terminate_future => info!("Received SIGTERM; shutting down"),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let config = CloudAppConfig::from_env()?;
    info!(
        app_registration_id = %config.connection.app_registration_id,
        phyhub_url = %config.connection.phyhub_url,
        data_residency = %config.data_residency,
        "Connecting Cloud App to PhyHub via phystack-hub-client"
    );

    let client = PhyHubClient::connect(PhyHubClientParams::CloudApp(config.connection.clone()))
        .await
        .context("failed to connect Cloud App to PhyHub")?;

    let mut active_twins: HashMap<String, ActiveCloudTwin> = HashMap::new();

    // Hydrate twins delivered during `cloudAppAuthenticated`.
    let initial_twins = client.get_cloud_twins();
    info!(count = initial_twins.len(), "Hydrating initial Cloud twins");
    for twin in initial_twins {
        upsert_cloud_twin(&mut active_twins, &client, &config, twin, "initial").await;
    }

    let mut created_rx = client.on_cloud_twin_created();
    let mut updated_rx = client.on_cloud_twin_updated();
    let mut deleted_rx = client.on_cloud_twin_deleted();

    let shutdown_future = wait_for_shutdown_signal();
    tokio::pin!(shutdown_future);

    loop {
        tokio::select! {
            () = &mut shutdown_future => {
                break;
            }
            created_event = created_rx.recv() => {
                match created_event {
                    Ok(lifecycle_event) => {
                        if let Some(twin) = lifecycle_event.twin {
                            upsert_cloud_twin(&mut active_twins, &client, &config, twin, "twinCreated").await;
                        }
                    }
                    Err(RecvError::Lagged(skipped_count)) => {
                        warn!(skipped_count, "Cloud twin created stream lagged");
                    }
                    Err(RecvError::Closed) => break,
                }
            }
            updated_event = updated_rx.recv() => {
                match updated_event {
                    Ok(lifecycle_event) => {
                        if let Some(twin) = lifecycle_event.twin {
                            upsert_cloud_twin(&mut active_twins, &client, &config, twin, "twinUpdated").await;
                        }
                    }
                    Err(RecvError::Lagged(skipped_count)) => {
                        warn!(skipped_count, "Cloud twin updated stream lagged");
                    }
                    Err(RecvError::Closed) => break,
                }
            }
            deleted_event = deleted_rx.recv() => {
                match deleted_event {
                    Ok(lifecycle_event) => {
                        remove_cloud_twin(&mut active_twins, &lifecycle_event.twin_id, "twinDeleted");
                    }
                    Err(RecvError::Lagged(skipped_count)) => {
                        warn!(skipped_count, "Cloud twin deleted stream lagged");
                    }
                    Err(RecvError::Closed) => break,
                }
            }
        }
    }

    for (_, active_twin) in active_twins.drain() {
        active_twin.stop();
    }
    client.disconnect();
    info!("Cloud App disconnected cleanly");
    Ok(())
}
