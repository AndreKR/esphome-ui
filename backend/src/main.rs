mod esphome;

use std::{
    collections::hash_map::DefaultHasher,
    collections::HashMap,
    ffi::OsString,
    hash::{Hash, Hasher},
    net::{Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket},
    path::{Path, PathBuf},
    process::{Command as StdCommand, Stdio},
    sync::Arc,
};

use anyhow::{anyhow, Context, Result};
use axum::{
    body::Body,
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Path as AxumPath, Query, State,
    },
    http::{header, HeaderValue, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::{get, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use clap::Parser;
use futures::Stream;
use if_addrs::IfAddr;
#[cfg(feature = "embed-frontend")]
use rust_embed::RustEmbed;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use socket2::{Domain, Protocol, SockRef, Socket, Type};
use tokio::{
    fs,
    io::{AsyncBufReadExt, BufReader},
    net::UdpSocket,
    process::Command,
    sync::{broadcast, Mutex, RwLock, Semaphore},
    time::{timeout, Duration},
};
use tokio_stream::{wrappers::BroadcastStream, StreamExt};
use tower_http::{cors::CorsLayer, services::ServeDir, trace::TraceLayer};
use uuid::Uuid;
use walkdir::WalkDir;

const UI_METADATA_FILE: &str = ".esphome-ui";
const LEGACY_SETTINGS_FILE: &str = "settings.json";
const UI_CACHE_DIR: &str = ".esphome-ui-cache";
const SCHEMA_HOST: &str = "https://schema.esphome.io";
const SCHEMA_ADAPTER_VERSION: &str = "schema-esphome-io-v1";
const DEVICE_METADATA_CONCURRENCY: usize = 4;
const DEVICE_METADATA_STREAM_INTERVAL: Duration = Duration::from_secs(30);
const UPDATE_REPOSITORY: &str = "andrekr/esphome-ui";
const UPDATE_RELEASE_TAG: &str = "latest";

#[derive(RustEmbed)]
#[cfg(feature = "embed-frontend")]
#[folder = "../frontend/dist"]
struct EmbeddedFrontend;

#[derive(Parser, Debug, Clone)]
struct Args {
    #[arg(long, env = "ESPHOME_UI_HOST", default_value = "127.0.0.1")]
    host: String,
    #[arg(long, env = "ESPHOME_UI_PORT", default_value_t = 6053)]
    port: u16,
    #[arg(long, env = "ESPHOME_UI_CONFIG_DIR", default_value = "config")]
    config_dir: PathBuf,
    #[arg(long, env = "ESPHOME_UI_FRONTEND_DIST")]
    frontend_dist: Option<PathBuf>,
    #[arg(long, hide = true)]
    apply_update: Option<PathBuf>,
    #[arg(long, hide = true, requires = "apply_update")]
    target_executable: Option<PathBuf>,
}

#[derive(Clone)]
struct AppState {
    data_dir: PathBuf,
    launch_args: Args,
    settings_path: PathBuf,
    jobs: Arc<RwLock<HashMap<Uuid, JobHandle>>>,
    device_metadata_permits: Arc<Semaphore>,
    device_metadata_cache: Arc<RwLock<HashMap<String, DeviceMetadata>>>,
    mdns_socket: Arc<Mutex<Option<MdnsSocket>>>,
    mdns_updates: broadcast::Sender<String>,
}

#[derive(Clone)]
struct JobHandle {
    meta: JobMeta,
    sender: broadcast::Sender<JobEvent>,
    events: Arc<RwLock<Vec<JobEvent>>>,
    cancel_sender: broadcast::Sender<()>,
}

struct MdnsSocket {
    socket: UdpSocket,
    options_socket: StdUdpSocket,
    interfaces: Vec<Ipv4Addr>,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    assets: Vec<GithubReleaseAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubReleaseAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UiUpdateResponse {
    version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileEntry {
    name: String,
    path: String,
    kind: EntryKind,
    size: Option<u64>,
    modified: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum EntryKind {
    File,
    Directory,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfigTreeNode {
    name: String,
    path: String,
    kind: EntryKind,
    file_kind: ConfigFileKind,
    folder_icon: Option<FolderIcon>,
    size: Option<u64>,
    modified: Option<DateTime<Utc>>,
    device: Option<DeviceMetadata>,
    children: Vec<ConfigTreeNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum ConfigFileKind {
    Folder,
    DeviceYaml,
    IncludeYaml,
    Secrets,
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum FolderIcon {
    Folder,
    Components,
    Includes,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FolderMetadata {
    icon: Option<FolderIcon>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeviceMetadata {
    name: Option<String>,
    platform: Option<String>,
    esphome_version: Option<String>,
    metadata_source: DeviceMetadataSource,
    online: DeviceOnlineStatus,
    update_available: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeviceMetadataStreamRequest {
    paths: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct DeviceMetadataStreamEvent {
    path: String,
    metadata: DeviceMetadata,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum DeviceMetadataSource {
    EspHome,
    ConfigurationError,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum DeviceOnlineStatus {
    Unknown,
    Online,
    Offline,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeviceSummary {
    name: String,
    path: String,
    size: u64,
    modified: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileContent {
    path: String,
    content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveFileRequest {
    path: String,
    content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateDirectoryRequest {
    path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    invocation: esphome::InvocationSettings,
    project_dir: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManagedInstallationInfo {
    status: ManagedInstallationStatus,
    version: Option<String>,
    install_dir: String,
    executable_path: String,
    install_dir_exists: bool,
    executable_exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum ManagedInstallationStatus {
    NotInstalled,
    Incomplete,
    Installed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EditorSchema {
    generated_by: String,
    components: Vec<EditorSchemaComponent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EditorSchemaComponent {
    key: String,
    description: String,
    children: Vec<EditorSchemaField>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EditorSchemaField {
    key: String,
    description: String,
    value_kind: EditorSchemaValueKind,
    values: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum EditorSchemaValueKind {
    Block,
    Boolean,
    Enum,
    String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            invocation: esphome::InvocationSettings::LocalBinary {
                executable: "esphome".into(),
            },
            project_dir: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunRequest {
    device_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LogsRequest {
    device_path: String,
    extra_args: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JobMeta {
    id: Uuid,
    kind: JobKind,
    device_path: String,
    status: JobStatus,
    started_at: DateTime<Utc>,
    finished_at: Option<DateTime<Utc>>,
    exit_code: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum JobKind {
    Compile,
    Ota,
    Publish,
    Logs,
    Install,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PublishEnvironment {
    device_name: Option<String>,
    mqtt_broker: Option<String>,
    mqtt_port: Option<u16>,
    mqtt_username: Option<String>,
    mqtt_password: Option<String>,
    mqtt_topic_prefix: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum JobStatus {
    Running,
    Succeeded,
    Failed,
    Canceled,
}

enum ProcessExit {
    Exited(Option<i32>),
    Canceled(Option<i32>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JobEvent {
    sequence: usize,
    timestamp: DateTime<Utc>,
    stream: OutputStream,
    line: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum OutputStream {
    Stdout,
    Stderr,
    System,
}

#[derive(Debug, Deserialize)]
struct SinceQuery {
    since: Option<usize>,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let args = Args::parse();
    if let Some(staged_executable) = &args.apply_update {
        let target_executable = args
            .target_executable
            .as_ref()
            .context("--target-executable is required with --apply-update")?;
        apply_update(staged_executable, target_executable, &args)?;
        return Ok(());
    }
    initialize_config_dir(&args.config_dir).await?;
    let data_dir = absolute_path(&args.config_dir)?;
    let (mdns_updates, _) = broadcast::channel(64);
    start_mdns_listener(mdns_updates.clone());

    let state = AppState {
        settings_path: data_dir.join(UI_METADATA_FILE),
        data_dir,
        launch_args: args.clone(),
        jobs: Arc::new(RwLock::new(HashMap::new())),
        device_metadata_permits: Arc::new(Semaphore::new(DEVICE_METADATA_CONCURRENCY)),
        device_metadata_cache: Arc::new(RwLock::new(HashMap::new())),
        mdns_socket: Arc::new(Mutex::new(None)),
        mdns_updates,
    };

    migrate_legacy_settings(&state.data_dir, &state.settings_path).await?;
    if !state.settings_path.exists() {
        write_json(&state.settings_path, &Settings::default()).await?;
    }

    let api = Router::new()
        .route("/health", get(|| async { "ok" }))
        .route("/ui-update", post(start_ui_update))
        .route("/settings", get(get_settings).put(save_settings))
        .route("/managed-installation", get(managed_installation_info))
        .route("/editor/schema", get(editor_schema))
        .route("/editor/schema-bundles/:name", get(editor_schema_bundle))
        .route("/config-tree", get(config_tree))
        .route("/device-metadata", get(device_metadata))
        .route("/device-metadata/stream", get(device_metadata_stream))
        .route("/devices", get(list_devices))
        .route("/files", get(read_file).put(save_file).delete(delete_file))
        .route("/directories", post(create_directory))
        .route("/local-components", get(list_local_components))
        .route("/includes", get(list_includes))
        .route("/jobs", get(list_jobs))
        .route("/jobs/:id/events", get(job_events))
        .route("/jobs/:id/cancel", post(cancel_job))
        .route("/firmware", get(download_firmware))
        .route("/commands/compile", post(run_compile))
        .route("/commands/ota", post(run_ota))
        .route("/commands/publish", post(run_publish))
        .route("/commands/logs", post(run_logs))
        .route("/commands/install-esphome", post(run_install_esphome))
        .with_state(state.clone());

    let mut app = Router::new()
        .nest("/api", api)
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http());

    if let Some(frontend_dist) = args.frontend_dist {
        app = app
            .fallback_service(ServeDir::new(frontend_dist).append_index_html_on_directories(true));
    } else {
        #[cfg(feature = "embed-frontend")]
        {
            app = app.fallback(get(serve_embedded_frontend));
        }
        #[cfg(not(feature = "embed-frontend"))]
        {
            tracing::warn!(
                "frontend is not served; pass --frontend-dist or build with --features embed-frontend"
            );
        }
    }

    let addr: SocketAddr = format!("{}:{}", args.host, args.port).parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    println!("ESPHome UI listening on http://{addr}");
    println!("Config directory: {}", state.data_dir.display());
    tracing::info!("listening on http://{addr}");
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(feature = "embed-frontend")]
async fn serve_embedded_frontend(uri: axum::http::Uri) -> Response {
    let requested_path = uri.path().trim_start_matches('/');
    let requested_path = if requested_path.is_empty() || requested_path.ends_with('/') {
        "index.html".to_string()
    } else {
        requested_path.to_string()
    };
    let (asset_path, asset) = match EmbeddedFrontend::get(&requested_path) {
        Some(asset) => (requested_path, asset),
        None => match EmbeddedFrontend::get("index.html") {
            Some(asset) => ("index.html".to_string(), asset),
            None => {
                return (StatusCode::NOT_FOUND, "embedded frontend is not available")
                    .into_response()
            }
        },
    };
    let mime = mime_guess::from_path(&asset_path).first_or_octet_stream();

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime.as_ref())
        .body(Body::from(asset.data.into_owned()))
        .unwrap_or_else(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to serve embedded frontend asset: {error}"),
            )
                .into_response()
        })
}

async fn initialize_config_dir(config_dir: &Path) -> Result<()> {
    fs::create_dir_all(config_dir).await?;
    fs::create_dir_all(config_dir.join("my_components")).await?;
    fs::create_dir_all(config_dir.join("includes")).await?;
    ensure_folder_metadata(&config_dir.join("my_components"), FolderIcon::Components).await?;
    ensure_folder_metadata(&config_dir.join("includes"), FolderIcon::Includes).await?;
    let secrets_path = config_dir.join("secrets.yaml");
    if !secrets_path.exists() {
        fs::write(
            secrets_path,
            b"# ESPHome secrets\nwifi_ssid: \"\"\nwifi_password: \"\"\n",
        )
        .await?;
    }
    Ok(())
}

async fn ensure_folder_metadata(path: &Path, icon: FolderIcon) -> Result<()> {
    let metadata_path = path.join(UI_METADATA_FILE);
    if !metadata_path.exists() {
        write_json(&metadata_path, &FolderMetadata { icon: Some(icon) }).await?;
    }
    Ok(())
}

async fn migrate_legacy_settings(config_dir: &Path, settings_path: &Path) -> Result<()> {
    let legacy_path = config_dir.join(LEGACY_SETTINGS_FILE);
    if settings_path.exists() || !legacy_path.exists() {
        return Ok(());
    }
    fs::rename(&legacy_path, settings_path)
        .await
        .with_context(|| {
            format!(
                "failed to migrate {} to {}",
                legacy_path.display(),
                settings_path.display()
            )
        })
}

async fn editor_schema(State(state): State<AppState>) -> ApiResult<Json<EditorSchema>> {
    let settings = read_settings(&state).await?;
    let project_dir = project_dir(&state, &settings).await?;
    let schema_version = resolve_schema_version(&settings, &project_dir).await?;
    let cache_path = editor_schema_cache_path(&project_dir, &schema_version)?;
    if let Ok(text) = fs::read_to_string(&cache_path).await {
        if let Ok(schema) = serde_json::from_str::<EditorSchema>(&text) {
            return Ok(Json(schema));
        }
    }

    let core_bundle = fetch_schema_bundle(&project_dir, &schema_version, "esphome").await?;
    let schema = editor_schema_from_core_bundle(&core_bundle)?;
    write_json(&cache_path, &schema).await?;
    Ok(Json(schema))
}

async fn editor_schema_bundle(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let settings = read_settings(&state).await?;
    let project_dir = project_dir(&state, &settings).await?;
    let schema_version = resolve_schema_version(&settings, &project_dir).await?;
    fetch_schema_bundle(&project_dir, &schema_version, &name)
        .await
        .map(Json)
}

fn editor_schema_cache_path(project_dir: &Path, schema_version: &str) -> Result<PathBuf> {
    let mut hasher = DefaultHasher::new();
    SCHEMA_ADAPTER_VERSION.hash(&mut hasher);
    schema_version.hash(&mut hasher);
    Ok(project_dir
        .join(UI_CACHE_DIR)
        .join(format!("editor-schema-{:016x}.json", hasher.finish())))
}

async fn resolve_schema_version(settings: &Settings, project_dir: &Path) -> ApiResult<String> {
    let requested = esphome::read_version(&settings.invocation, project_dir)
        .await
        .as_deref()
        .map(schema_version_from_esphome_version)
        .unwrap_or_else(|| "dev".to_string());
    resolve_published_schema_version(&requested).await
}

fn schema_version_from_esphome_version(raw: &str) -> String {
    let version = raw.trim().trim_start_matches("Version:").trim();
    if version.is_empty()
        || version.eq_ignore_ascii_case("unknown")
        || version.to_ascii_lowercase().contains("dev")
    {
        return "dev".to_string();
    }
    version
        .split_whitespace()
        .find(|part| {
            part.chars()
                .next()
                .is_some_and(|char| char.is_ascii_digit())
        })
        .unwrap_or(version)
        .trim_matches(|char: char| char == ',' || char == ';')
        .to_string()
}

fn schema_bundle_cache_path(
    project_dir: &Path,
    schema_version: &str,
    name: &str,
) -> Result<PathBuf> {
    let mut hasher = DefaultHasher::new();
    SCHEMA_ADAPTER_VERSION.hash(&mut hasher);
    schema_version.hash(&mut hasher);
    Ok(project_dir.join(UI_CACHE_DIR).join(format!(
        "schema-bundle-{:016x}-{}.json",
        hasher.finish(),
        sanitize_schema_bundle_name(name)
    )))
}

fn sanitize_schema_bundle_name(name: &str) -> String {
    name.chars()
        .filter(|char| char.is_ascii_alphanumeric() || *char == '_' || *char == '-')
        .collect::<String>()
}

async fn resolve_published_schema_version(schema_version: &str) -> ApiResult<String> {
    let requested = if schema_version.trim().is_empty() {
        "dev"
    } else {
        schema_version.trim()
    };
    if requested == "dev"
        || fetch_schema_bundle_version(requested, "esphome")
            .await?
            .is_some()
    {
        return Ok(requested.to_string());
    }
    if fetch_schema_bundle_version("dev", "esphome")
        .await?
        .is_some()
    {
        return Ok("dev".to_string());
    }
    Err(ApiError::service_unavailable(
        "ESPHome dev schema is unavailable",
    ))
}

async fn fetch_schema_bundle(
    project_dir: &Path,
    schema_version: &str,
    name: &str,
) -> ApiResult<serde_json::Value> {
    let name = normalize_schema_bundle_name(name)?;
    let cache_path = schema_bundle_cache_path(project_dir, schema_version, &name)?;
    if let Ok(text) = fs::read_to_string(&cache_path).await {
        if let Ok(bundle) = serde_json::from_str::<serde_json::Value>(&text) {
            return Ok(bundle);
        }
    }

    let bundle = fetch_schema_bundle_version(schema_version, &name)
        .await?
        .ok_or_else(|| {
            ApiError::service_unavailable(format!("ESPHome schema bundle `{name}` is unavailable"))
        })?;
    write_json(&cache_path, &bundle).await?;
    Ok(bundle)
}

fn normalize_schema_bundle_name(name: &str) -> ApiResult<String> {
    let name = if name == "core" { "esphome" } else { name };
    if name.is_empty()
        || !name
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || char == '_' || char == '-')
    {
        return Err(ApiError::bad_request("invalid schema bundle name"));
    }
    Ok(name.to_string())
}

async fn fetch_schema_bundle_version(
    version: &str,
    name: &str,
) -> ApiResult<Option<serde_json::Value>> {
    let url = format!("{SCHEMA_HOST}/{version}/{name}.json");
    let response = timeout(
        Duration::from_secs(30),
        reqwest::Client::new()
            .get(&url)
            .header(
                reqwest::header::USER_AGENT,
                "esphome-ui (https://github.com/esphome-ui)",
            )
            .send(),
    )
    .await
    .map_err(|_| ApiError::service_unavailable("ESPHome schema request timed out"))?
    .map_err(|error| {
        ApiError::service_unavailable(format!(
            "failed to fetch ESPHome schema from {url}: {error}"
        ))
    })?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err(ApiError::service_unavailable(format!(
            "ESPHome schema request failed from {url}: HTTP {}",
            response.status()
        )));
    }
    let text = response.text().await.map_err(|error| {
        ApiError::service_unavailable(format!("failed to read ESPHome schema response: {error}"))
    })?;
    serde_json::from_str(&text).map(Some).map_err(|error| {
        ApiError::service_unavailable(format!("invalid ESPHome schema JSON: {error}"))
    })
}

fn editor_schema_from_core_bundle(root: &serde_json::Value) -> ApiResult<EditorSchema> {
    let mut components = Vec::new();
    if let Some(esphome) = root.get("esphome") {
        if let Some(component) = component_from_language_schema_entry("esphome", esphome) {
            components.push(component);
        }
    }
    if let Some(core) = root.get("core") {
        push_core_catalog_components(&mut components, core, "components", false);
        push_core_catalog_components(&mut components, core, "platforms", true);
    }
    components.sort_by(|left, right| left.key.cmp(&right.key));
    components.dedup_by(|left, right| left.key == right.key);
    if components.is_empty() {
        return Err(ApiError::service_unavailable(
            "ESPHome schema produced no component completions",
        ));
    }
    Ok(EditorSchema {
        generated_by: "schema.esphome.io".into(),
        components,
    })
}

fn push_core_catalog_components(
    components: &mut Vec<EditorSchemaComponent>,
    core: &serde_json::Value,
    key: &str,
    platform_group: bool,
) {
    let Some(catalog) = core.get(key).and_then(|value| value.as_object()) else {
        return;
    };
    for (component_key, value) in catalog {
        let description = language_schema_description(
            component_key,
            value,
            &format!("ESPHome `{component_key}` component."),
        );
        let children = if platform_group {
            vec![EditorSchemaField {
                key: "platform".into(),
                description: format!("ESPHome `{component_key}` platform."),
                value_kind: EditorSchemaValueKind::String,
                values: Vec::new(),
            }]
        } else {
            Vec::new()
        };
        components.push(EditorSchemaComponent {
            key: component_key.clone(),
            description,
            children,
        });
    }
}

fn component_from_language_schema_entry(
    key: &str,
    value: &serde_json::Value,
) -> Option<EditorSchemaComponent> {
    let children = if let Some(config_vars) = config_vars_from_language_schema_entry(value) {
        let mut fields = config_vars
            .iter()
            .map(|(field_key, field_value)| field_from_language_schema_var(field_key, field_value))
            .collect::<Vec<_>>();
        fields.sort_by(|left, right| left.key.cmp(&right.key));
        fields
    } else if value
        .get("components")
        .and_then(|components| components.as_object())
        .is_some()
    {
        vec![EditorSchemaField {
            key: "platform".into(),
            description: format!("ESPHome `{key}` platform."),
            value_kind: EditorSchemaValueKind::String,
            values: Vec::new(),
        }]
    } else {
        return None;
    };

    Some(EditorSchemaComponent {
        key: key.into(),
        description: language_schema_description(
            key,
            value,
            &format!("ESPHome `{key}` component."),
        ),
        children,
    })
}

fn config_vars_from_language_schema_entry(
    value: &serde_json::Value,
) -> Option<&serde_json::Map<String, serde_json::Value>> {
    value
        .pointer("/schemas/CONFIG_SCHEMA/schema/config_vars")
        .and_then(|config_vars| config_vars.as_object())
}

fn field_from_language_schema_var(key: &str, value: &serde_json::Value) -> EditorSchemaField {
    EditorSchemaField {
        key: key.into(),
        description: language_schema_description(
            key,
            value,
            &language_schema_field_summary(key, value),
        ),
        value_kind: editor_schema_value_kind(value),
        values: language_schema_values(value),
    }
}

fn editor_schema_value_kind(value: &serde_json::Value) -> EditorSchemaValueKind {
    if value
        .get("is_list")
        .and_then(|is_list| is_list.as_bool())
        .unwrap_or(false)
    {
        return EditorSchemaValueKind::Block;
    }

    match value.get("type").and_then(|value_type| value_type.as_str()) {
        Some("boolean") => EditorSchemaValueKind::Boolean,
        Some("enum") => EditorSchemaValueKind::Enum,
        Some("schema" | "typed" | "trigger" | "registry" | "pin") => EditorSchemaValueKind::Block,
        _ => EditorSchemaValueKind::String,
    }
}

fn language_schema_values(value: &serde_json::Value) -> Vec<String> {
    let values = match value.get("values") {
        Some(serde_json::Value::Object(values)) => values.keys().cloned().collect(),
        Some(serde_json::Value::Array(values)) => values
            .iter()
            .filter_map(|value| {
                value
                    .as_str()
                    .map(ToOwned::to_owned)
                    .or_else(|| value.as_i64().map(|number| number.to_string()))
            })
            .collect(),
        _ => Vec::new(),
    };

    let mut values = values;
    values.sort();
    values.dedup();
    values
}

fn language_schema_description(key: &str, value: &serde_json::Value, fallback: &str) -> String {
    let mut parts = Vec::new();
    if let Some(docs) = value.get("docs").and_then(|docs| docs.as_str()) {
        if !docs.trim().is_empty() {
            parts.push(docs.trim().to_string());
        }
    } else if let Some(description) = value
        .get("description")
        .and_then(|description| description.as_str())
    {
        if !description.trim().is_empty() {
            parts.push(description.trim().to_string());
        }
    }

    if let Some(default) = value.get("default") {
        let default = match default {
            serde_json::Value::String(text) => Some(text.clone()),
            serde_json::Value::Bool(value) => Some(value.to_string()),
            serde_json::Value::Number(value) => Some(value.to_string()),
            _ => None,
        };
        if let Some(default) = default {
            parts.push(format!("Default: {default}"));
        }
    }

    if parts.is_empty() {
        fallback.to_string()
    } else {
        format!("{}\n\n`{key}`", parts.join("\n\n"))
    }
}

fn language_schema_field_summary(key: &str, value: &serde_json::Value) -> String {
    let mut parts = vec![format!("{}.", humanize_schema_key(key))];
    let value_type = value
        .get("type")
        .and_then(|value_type| value_type.as_str())
        .map(humanize_schema_type);
    if let Some(value_type) = value_type {
        if value
            .get("is_list")
            .and_then(|is_list| is_list.as_bool())
            .unwrap_or(false)
        {
            parts.push(format!("List of {value_type}."));
        } else {
            parts.push(format!("Type: {value_type}."));
        }
    } else if value
        .get("is_list")
        .and_then(|is_list| is_list.as_bool())
        .unwrap_or(false)
    {
        parts.push("List value.".into());
    }

    if let Some(key_kind) = value.get("key").and_then(|key_kind| key_kind.as_str()) {
        match key_kind {
            "Required" => parts.push("Required.".into()),
            "Optional" => parts.push("Optional.".into()),
            "GeneratedID" => parts.push("Generated ID.".into()),
            "String" => parts.push("Arbitrary string key.".into()),
            _ => {}
        }
    }

    parts.join("\n\n")
}

fn humanize_schema_key(key: &str) -> String {
    let words = key
        .split(['_', '-', '.'])
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>();
    if words.is_empty() {
        key.to_string()
    } else {
        words.join(" ")
    }
}

fn humanize_schema_type(value_type: &str) -> &'static str {
    match value_type {
        "boolean" => "boolean",
        "enum" => "one of the listed values",
        "integer" => "integer",
        "pin" => "pin",
        "registry" => "registry entry",
        "schema" => "mapping",
        "string" => "string",
        "trigger" => "automation trigger",
        "typed" => "typed mapping",
        "use_id" => "ID reference",
        _ => "value",
    }
}

async fn config_tree(State(state): State<AppState>) -> ApiResult<Json<ConfigTreeNode>> {
    build_config_tree(&state.data_dir, &state.data_dir)
        .await
        .map(Json)
}

async fn device_metadata(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> ApiResult<Json<DeviceMetadata>> {
    let path = query
        .get("path")
        .ok_or_else(|| ApiError::bad_request("missing path"))?;
    load_device_metadata_for_path(&state, path).await.map(Json)
}

async fn load_device_metadata_for_path(state: &AppState, path: &str) -> ApiResult<DeviceMetadata> {
    let absolute = resolve_data_path(state, path)?;
    if !is_device_yaml(&state.data_dir, &absolute) {
        return Err(ApiError::bad_request("path is not a device YAML"));
    }
    let _permit = state
        .device_metadata_permits
        .acquire()
        .await
        .map_err(|_| ApiError::service_unavailable("device metadata loader is unavailable"))?;
    let settings = read_settings(&state).await?;
    let project_dir = project_dir(&state, &settings).await?;
    let metadata = read_device_metadata(state, &absolute, &settings, &project_dir).await;
    if matches!(&metadata.metadata_source, DeviceMetadataSource::EspHome) {
        state
            .device_metadata_cache
            .write()
            .await
            .insert(path.to_string(), metadata.clone());
    }
    Ok(metadata)
}

async fn device_metadata_stream(
    State(state): State<AppState>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_device_metadata_stream(state, socket))
}

async fn handle_device_metadata_stream(state: AppState, mut socket: WebSocket) {
    // Wait for the initial request that defines the device paths to monitor.
    let Some(Ok(Message::Text(text))) = socket.recv().await else {
        return;
    };
    let Ok(request) = serde_json::from_str::<DeviceMetadataStreamRequest>(&text) else {
        let _ = socket
            .send(Message::Text(r#"{"error":"invalid request"}"#.into()))
            .await;
        return;
    };

    // Ignore blank paths.
    let paths = request
        .paths
        .into_iter()
        .filter(|path| !path.trim().is_empty())
        .collect::<Vec<_>>();
    if paths.is_empty() {
        return;
    }

    // Answer from the cache first.
    let cached_metadata = state.device_metadata_cache.read().await.clone();
    for path in &paths {
        let Some(metadata) = cached_metadata.get(path).cloned() else {
            continue;
        };
        let event = DeviceMetadataStreamEvent {
            path: path.clone(),
            metadata: DeviceMetadata {
                online: DeviceOnlineStatus::Unknown,
                ..metadata
            },
        };
        let Ok(text) = serde_json::to_string(&event) else {
            return;
        };
        if socket.send(Message::Text(text)).await.is_err() {
            return;
        }
    }

    // Resolve the config.
    // Instead of doing that in the auto-refresh loop, the frontend will reconnect
    // when this needs to run again.
    let results = futures::stream::iter(paths.clone().into_iter().map(|path| {
        let state = state.clone();
        async move {
            let result = load_device_metadata_for_path(&state, &path).await;
            (path, result)
        }
    }));
    let mut results = futures::StreamExt::buffer_unordered(results, paths.len());
    let mut metadata_by_path = HashMap::new();
    let mut mdns_updates = state.mdns_updates.subscribe();

    // Send each result as soon as its lookup finishes.
    while let Some((path, result)) = futures::StreamExt::next(&mut results).await {
        match result {
            Ok(metadata) => {
                metadata_by_path.insert(path.clone(), metadata.clone());
                let event = DeviceMetadataStreamEvent { path, metadata };
                let Ok(text) = serde_json::to_string(&event) else {
                    return;
                };
                if socket.send(Message::Text(text)).await.is_err() {
                    return;
                }
            }
            Err(error) => {
                tracing::debug!(path, error = %error.message, "device metadata stream skipped path")
            }
        }
    }

    loop {
        tokio::select! {
            // Refresh online status regularly
            _ = tokio::time::sleep(DEVICE_METADATA_STREAM_INTERVAL) => {
                let status_targets = metadata_by_path
                    .iter()
                    .filter(|(_, metadata)| matches!(&metadata.metadata_source, DeviceMetadataSource::EspHome))
                    .filter_map(|(path, metadata)| metadata.name.as_deref().map(|name| (path.clone(), name.to_string())))
                    .collect::<Vec<_>>();
                for (path, name) in status_targets {
                    let online = resolve_lan_status(&state.mdns_socket, Some(&name)).await;
                    let Some(metadata) = metadata_by_path.get_mut(&path) else {
                        continue;
                    };
                    metadata.online = online;
                    let event = DeviceMetadataStreamEvent {
                        path,
                        metadata: metadata.clone(),
                    };
                    let Ok(text) = serde_json::to_string(&event) else {
                        return;
                    };
                    if socket.send(Message::Text(text)).await.is_err() {
                        return;
                    }
                }
            }
            // Refresh online status when a device announces itself
            announcement = mdns_updates.recv() => {
                let Ok(hostname) = announcement else {
                    continue;
                };
                let matching_paths = metadata_by_path
                    .iter()
                    .filter(|(_, metadata)| matches!(&metadata.metadata_source, DeviceMetadataSource::EspHome))
                    .filter_map(|(path, metadata)| {
                        let name = metadata.name.as_deref()?;
                        (format!("{}.local", name.trim_end_matches('.')).eq_ignore_ascii_case(&hostname))
                            .then(|| path.clone())
                    })
                    .collect::<Vec<_>>();
                for path in matching_paths {
                    let Some(metadata) = metadata_by_path.get_mut(&path) else {
                        continue;
                    };
                    metadata.online = DeviceOnlineStatus::Online;
                    let event = DeviceMetadataStreamEvent {
                        path,
                        metadata: metadata.clone(),
                    };
                    let Ok(text) = serde_json::to_string(&event) else {
                        return;
                    };
                    if socket.send(Message::Text(text)).await.is_err() {
                        return;
                    }
                }
            }
            // A close or socket error ends the stream; other messages are ignored.
            message = socket.recv() => {
                if message.is_none() || matches!(message, Some(Ok(Message::Close(_)) | Err(_))) {
                    return;
                }
            }
        }
    }
}

async fn list_devices(State(state): State<AppState>) -> ApiResult<Json<Vec<DeviceSummary>>> {
    let root = state.data_dir.clone();
    let mut devices = Vec::new();
    let mut entries = fs::read_dir(&root).await?;
    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();
        if !entry.file_type().await?.is_file() {
            continue;
        }
        let is_yaml = is_device_yaml(&root, &path);
        if !is_yaml {
            continue;
        }
        let meta = fs::metadata(&path).await?;
        devices.push(DeviceSummary {
            name: path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("device")
                .to_string(),
            path: relative_slash(&root, &path)?,
            size: meta.len(),
            modified: meta.modified().ok().map(DateTime::<Utc>::from),
        });
    }
    devices.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Json(devices))
}

async fn build_config_tree(root: &Path, path: &Path) -> ApiResult<ConfigTreeNode> {
    let meta = fs::metadata(path).await?;
    let is_dir = meta.is_dir();
    let name = if path == root {
        "config".to_string()
    } else {
        path.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("config")
            .to_string()
    };
    let relative = if path == root {
        String::new()
    } else {
        relative_slash(root, path)?
    };
    let file_kind = classify_config_file(root, path, is_dir);
    let folder_icon = if is_dir {
        read_folder_metadata(path)
            .await
            .ok()
            .and_then(|metadata| metadata.icon)
    } else {
        None
    };
    let device = if matches!(file_kind, ConfigFileKind::DeviceYaml) {
        Some(DeviceMetadata {
            name: None,
            platform: None,
            esphome_version: None,
            metadata_source: DeviceMetadataSource::Unavailable,
            online: DeviceOnlineStatus::Unknown,
            update_available: None,
        })
    } else {
        None
    };
    let mut children = Vec::new();
    if is_dir {
        let mut read_dir = fs::read_dir(path).await?;
        while let Some(entry) = read_dir.next_entry().await? {
            let child_path = entry.path();
            if should_hide_config_path(root, &child_path) {
                continue;
            }
            children.push(Box::pin(build_config_tree(root, &child_path)).await?);
        }
        children.sort_by(|a, b| match (&a.kind, &b.kind) {
            (EntryKind::Directory, EntryKind::File) => std::cmp::Ordering::Less,
            (EntryKind::File, EntryKind::Directory) => std::cmp::Ordering::Greater,
            _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
        });
    }
    Ok(ConfigTreeNode {
        name,
        path: relative,
        kind: if is_dir {
            EntryKind::Directory
        } else {
            EntryKind::File
        },
        file_kind,
        folder_icon,
        size: meta.is_file().then_some(meta.len()),
        modified: meta.modified().ok().map(DateTime::<Utc>::from),
        device,
        children,
    })
}

fn should_hide_config_path(root: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(root) else {
        return true;
    };
    let first = relative
        .components()
        .next()
        .and_then(|component| component.as_os_str().to_str());
    let file_name = path.file_name().and_then(|s| s.to_str());
    matches!(
        first,
        Some(".esphome") | Some(esphome::MANAGED_INSTALL_DIR) | Some(UI_CACHE_DIR)
    ) || matches!(file_name, Some(UI_METADATA_FILE))
}

fn classify_config_file(root: &Path, path: &Path, is_dir: bool) -> ConfigFileKind {
    if is_dir {
        return ConfigFileKind::Folder;
    }
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if matches!(file_name, "secrets.yaml" | "secrets.yml") {
        return ConfigFileKind::Secrets;
    }
    if is_device_yaml(root, path) {
        return ConfigFileKind::DeviceYaml;
    }
    if is_yaml_file(path) {
        return ConfigFileKind::IncludeYaml;
    }
    ConfigFileKind::Other
}

fn is_yaml_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|s| s.to_str()),
        Some("yaml" | "yml")
    )
}

fn is_device_yaml(root: &Path, path: &Path) -> bool {
    if !is_yaml_file(path) || path.parent() != Some(root) {
        return false;
    }
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    !matches!(file_name, "secrets.yaml" | "secrets.yml")
}

async fn read_device_metadata(
    state: &AppState,
    path: &Path,
    settings: &Settings,
    project_dir: &Path,
) -> DeviceMetadata {
    // Resolve the YAML through ESPHome for substitutions, packages, includes, and secrets.
    let config_arg = relative_slash(project_dir, path)
        .unwrap_or_else(|_| path.to_string_lossy().replace('\\', "/"));
    let resolved_config =
        match esphome::read_resolved_config(&settings.invocation, project_dir, &config_arg).await {
            Ok(config) => config,
            Err(error) => {
                tracing::debug!(path = %config_arg, error, "device metadata unavailable");
                let metadata_source = if esphome::read_version(&settings.invocation, project_dir)
                    .await
                    .is_some()
                {
                    DeviceMetadataSource::ConfigurationError
                } else {
                    DeviceMetadataSource::Unavailable
                };
                return DeviceMetadata {
                    name: None,
                    platform: None,
                    esphome_version: None,
                    metadata_source,
                    online: DeviceOnlineStatus::Unknown,
                    update_available: None,
                };
            }
        };

    // Read ESPHome's local build record for supplemental build-version data.
    let storage = read_device_storage(project_dir, path).await;

    // Get the device identity and platform from the resolved configuration
    let esphome = yaml_mapping_get(&resolved_config, "esphome");
    let name = esphome
        .and_then(|value| yaml_mapping_get(value, "name"))
        .and_then(yaml_string);
    let platform = device_platform_from_config(&resolved_config);

    // The installed version was recorded when ESPHome built the firmware
    let esphome_version = storage
        .as_ref()
        .and_then(|value| value.get("esphome_version"))
        .and_then(|value| value.as_str())
        .map(str::to_string);

    // Compare that recorded build version with the configured ESPHome invocation.
    let current_version = esphome::read_version(&settings.invocation, project_dir)
        .await
        .as_deref()
        .map(schema_version_from_esphome_version);
    let update_available = esphome_version
        .as_ref()
        .zip(current_version.as_ref())
        .map(|(built, current)| built != current);

    // Query the device's mDNS hostname to determine the current LAN status.
    let online = resolve_lan_status(&state.mdns_socket, name.as_deref()).await;

    // Combine resolved-config metadata, supplemental build state, and live LAN status.
    DeviceMetadata {
        name: name.or_else(|| {
            path.file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_string)
        }),
        platform,
        esphome_version,
        metadata_source: DeviceMetadataSource::EspHome,
        online,
        update_available,
    }
}

async fn read_publish_environment(
    path: &Path,
    settings: &Settings,
    project_dir: &Path,
) -> Option<PublishEnvironment> {
    let config_arg = relative_slash(project_dir, path)
        .unwrap_or_else(|_| path.to_string_lossy().replace('\\', "/"));
    let config = esphome::read_resolved_config(&settings.invocation, project_dir, &config_arg)
        .await
        .ok()?;
    let esphome = yaml_mapping_get(&config, "esphome");
    let mqtt = yaml_mapping_get(&config, "mqtt");
    Some(PublishEnvironment {
        device_name: esphome
            .and_then(|value| yaml_mapping_get(value, "name"))
            .and_then(yaml_string),
        mqtt_broker: mqtt
            .and_then(|value| yaml_mapping_get(value, "broker"))
            .and_then(yaml_string),
        mqtt_port: mqtt
            .and_then(|value| yaml_mapping_get(value, "port"))
            .and_then(yaml_u16),
        mqtt_username: mqtt
            .and_then(|value| yaml_mapping_get(value, "username"))
            .and_then(yaml_string),
        mqtt_password: mqtt
            .and_then(|value| yaml_mapping_get(value, "password"))
            .and_then(yaml_string),
        mqtt_topic_prefix: mqtt
            .and_then(|value| yaml_mapping_get(value, "topic_prefix"))
            .and_then(yaml_string),
    })
}

async fn read_device_storage(project_dir: &Path, path: &Path) -> Option<serde_json::Value> {
    let file_name = path.file_name()?.to_str()?;
    let storage_path = project_dir
        .join(".esphome")
        .join("storage")
        .join(format!("{file_name}.json"));
    let text = fs::read_to_string(storage_path).await.ok()?;
    serde_json::from_str(&text).ok()
}

fn device_platform_from_config(config: &serde_yaml::Value) -> Option<String> {
    const TARGET_PLATFORMS: &[&str] = &[
        "esp32",
        "esp8266",
        "rp2040",
        "bk72xx",
        "rtl87xx",
        "libretiny",
        "host",
        "ln882x",
        "nrf52",
    ];
    TARGET_PLATFORMS
        .iter()
        .find(|platform| yaml_mapping_get(config, platform).is_some())
        .map(|platform| (*platform).to_string())
}

fn yaml_mapping_get<'a>(value: &'a serde_yaml::Value, key: &str) -> Option<&'a serde_yaml::Value> {
    value
        .as_mapping()?
        .get(serde_yaml::Value::String(key.to_string()))
}

fn yaml_string(value: &serde_yaml::Value) -> Option<String> {
    match value {
        serde_yaml::Value::String(value) => Some(value.clone()),
        serde_yaml::Value::Number(value) => Some(value.to_string()),
        serde_yaml::Value::Bool(value) => Some(value.to_string()),
        _ => None,
    }
}

fn yaml_u16(value: &serde_yaml::Value) -> Option<u16> {
    match value {
        serde_yaml::Value::Number(value) => {
            value.as_u64().and_then(|value| u16::try_from(value).ok())
        }
        serde_yaml::Value::String(value) => value.parse().ok(),
        _ => None,
    }
}

async fn resolve_lan_status(
    mdns_socket: &Arc<Mutex<Option<MdnsSocket>>>,
    name: Option<&str>,
) -> DeviceOnlineStatus {
    let Some(name) = name.map(str::trim).filter(|name| !name.is_empty()) else {
        return DeviceOnlineStatus::Unknown;
    };
    let hostname = format!("{}.local", name.trim_end_matches('.'));
    match mdns_resolve_ipv4(mdns_socket, &hostname).await {
        Some(true) => DeviceOnlineStatus::Online,
        Some(false) => DeviceOnlineStatus::Offline,
        None => DeviceOnlineStatus::Unknown,
    }
}

async fn mdns_resolve_ipv4(
    mdns_socket: &Arc<Mutex<Option<MdnsSocket>>>,
    address: &str,
) -> Option<bool> {
    let Ok(query) = build_mdns_query(address) else {
        tracing::warn!(address, "could not build mDNS query");
        return None;
    };
    let mut socket = mdns_socket.lock().await;
    if socket.is_none() {
        match open_mdns_socket() {
            Ok(new_socket) => *socket = Some(new_socket),
            Err(error) => {
                tracing::warn!(%error, "could not open mDNS socket");
                return None;
            }
        }
    }
    let socket = socket.as_ref()?;
    let mut discarded = [0_u8; 1500];
    while socket.socket.try_recv_from(&mut discarded).is_ok() {}
    for interface in &socket.interfaces {
        if let Err(error) = SockRef::from(&socket.options_socket).set_multicast_if_v4(interface) {
            tracing::warn!(%error, %interface, "could not select mDNS network interface");
            continue;
        }
        if let Err(error) = socket
            .socket
            .send_to(&query, (Ipv4Addr::new(224, 0, 0, 251), 5353))
            .await
        {
            tracing::warn!(%error, address, %interface, "could not send mDNS query");
        }
    }
    let deadline = tokio::time::sleep(Duration::from_secs(1));
    tokio::pin!(deadline);
    let mut buffer = [0_u8; 1500];
    loop {
        tokio::select! {
            _ = &mut deadline => return Some(false),
            received = socket.socket.recv_from(&mut buffer) => {
                let Ok((len, _)) = received else {
                    return None;
                };
                if mdns_response_ipv4_names(&buffer[..len])
                    .iter()
                    .any(|hostname| hostname.eq_ignore_ascii_case(address.trim_end_matches('.')))
                {
                    return Some(true);
                }
            }
        }
    }
}

fn open_mdns_socket() -> Result<MdnsSocket> {
    let interfaces = mdns_interfaces()?;
    if interfaces.is_empty() {
        return Err(anyhow!("no non-loopback IPv4 interface is available"));
    }
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    #[cfg(unix)]
    socket.set_reuse_port(true)?;
    socket.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, 5353)).into())?;

    let socket: StdUdpSocket = socket.into();
    socket.set_nonblocking(true)?;
    let options_socket = socket.try_clone()?;
    let socket = UdpSocket::from_std(socket)?;
    let group = Ipv4Addr::new(224, 0, 0, 251);
    for interface in &interfaces {
        socket.join_multicast_v4(group, *interface)?;
    }
    Ok(MdnsSocket {
        socket,
        options_socket,
        interfaces,
    })
}

fn start_mdns_listener(updates: broadcast::Sender<String>) {
    let Ok(socket) = open_mdns_socket() else {
        tracing::warn!("could not open mDNS announcement listener");
        return;
    };
    tokio::spawn(async move {
        let mut buffer = [0_u8; 1500];
        loop {
            let Ok((len, _)) = socket.socket.recv_from(&mut buffer).await else {
                return;
            };
            for hostname in mdns_response_ipv4_names(&buffer[..len]) {
                let _ = updates.send(hostname);
            }
        }
    });
}

fn mdns_interfaces() -> Result<Vec<Ipv4Addr>> {
    Ok(if_addrs::get_if_addrs()?
        .into_iter()
        .filter(|interface| !interface.is_loopback())
        .filter_map(|interface| match interface.addr {
            IfAddr::V4(address) => Some(address.ip),
            IfAddr::V6(_) => None,
        })
        .collect())
}

fn build_mdns_query(address: &str) -> Result<Vec<u8>> {
    let mut packet = vec![
        0, 0, // transaction id
        0, 0, // flags
        0, 1, // questions
        0, 0, // answers
        0, 0, // authority records
        0, 0, // additional records
    ];
    for label in address.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(anyhow!("invalid mDNS label"));
        }
        packet.push(label.len() as u8);
        packet.extend_from_slice(label.as_bytes());
    }
    packet.push(0);
    packet.extend_from_slice(&[
        0, 1, // A
        0, 1, // IN with multicast response
    ]);
    Ok(packet)
}

fn mdns_response_ipv4_names(packet: &[u8]) -> Vec<String> {
    if packet.len() < 12 {
        return Vec::new();
    }
    let questions = u16::from_be_bytes([packet[4], packet[5]]) as usize;
    let answers = u16::from_be_bytes([packet[6], packet[7]]) as usize
        + u16::from_be_bytes([packet[8], packet[9]]) as usize
        + u16::from_be_bytes([packet[10], packet[11]]) as usize;
    let mut offset = 12;
    for _ in 0..questions {
        if read_dns_name(packet, &mut offset).is_none() || offset + 4 > packet.len() {
            return Vec::new();
        }
        offset += 4;
    }
    let mut names = Vec::new();
    for _ in 0..answers {
        let Some(name) = read_dns_name(packet, &mut offset) else {
            return Vec::new();
        };
        if offset + 10 > packet.len() {
            return Vec::new();
        }
        let record_type = u16::from_be_bytes([packet[offset], packet[offset + 1]]);
        let record_class = u16::from_be_bytes([packet[offset + 2], packet[offset + 3]]) & 0x7fff;
        let data_len = u16::from_be_bytes([packet[offset + 8], packet[offset + 9]]) as usize;
        offset += 10;
        if offset + data_len > packet.len() {
            return Vec::new();
        }
        if record_type == 1 && record_class == 1 && data_len == 4 {
            names.push(name);
        }
        offset += data_len;
    }
    names
}

fn read_dns_name(packet: &[u8], offset: &mut usize) -> Option<String> {
    let mut labels = Vec::new();
    let mut cursor = *offset;
    let mut jumped = false;
    let mut jumps = 0;
    loop {
        let length = *packet.get(cursor)?;
        cursor += 1;
        if length == 0 {
            if !jumped {
                *offset = cursor;
            }
            return Some(labels.join("."));
        }
        if length & 0xc0 == 0xc0 {
            let next = *packet.get(cursor)?;
            cursor += 1;
            if !jumped {
                *offset = cursor;
                jumped = true;
            }
            cursor = (((length & 0x3f) as usize) << 8) | next as usize;
            jumps += 1;
            if jumps > 16 {
                return None;
            }
            continue;
        }
        if length & 0xc0 != 0 {
            return None;
        }
        let end = cursor.checked_add(length as usize)?;
        let label = std::str::from_utf8(packet.get(cursor..end)?).ok()?;
        labels.push(label.to_string());
        cursor = end;
        if !jumped {
            *offset = cursor;
        }
        if cursor > packet.len() {
            return None;
        }
    }
}

async fn read_folder_metadata(path: &Path) -> Result<FolderMetadata> {
    let content = fs::read_to_string(path.join(UI_METADATA_FILE)).await?;
    Ok(serde_json::from_str(&content)?)
}

async fn list_local_components(State(state): State<AppState>) -> ApiResult<Json<Vec<FileEntry>>> {
    list_tree(state.data_dir.join("my_components"))
        .await
        .map(Json)
}

async fn list_includes(State(state): State<AppState>) -> ApiResult<Json<Vec<FileEntry>>> {
    list_tree(state.data_dir.join("includes")).await.map(Json)
}

async fn read_file(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> ApiResult<Json<FileContent>> {
    let path = query
        .get("path")
        .ok_or_else(|| ApiError::bad_request("missing path"))?;
    let absolute = resolve_data_path(&state, path)?;
    let content = fs::read_to_string(&absolute).await?;
    Ok(Json(FileContent {
        path: normalize_user_path(path),
        content,
    }))
}

async fn save_file(
    State(state): State<AppState>,
    Json(payload): Json<SaveFileRequest>,
) -> ApiResult<Json<FileContent>> {
    let absolute = resolve_data_path(&state, &payload.path)?;
    if let Some(parent) = absolute.parent() {
        fs::create_dir_all(parent).await?;
    }
    fs::write(&absolute, payload.content.as_bytes()).await?;
    Ok(Json(payload.into()))
}

async fn delete_file(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> ApiResult<StatusCode> {
    let path = query
        .get("path")
        .ok_or_else(|| ApiError::bad_request("missing path"))?;
    let absolute = resolve_data_path(&state, path)?;
    let meta = fs::metadata(&absolute).await?;
    if meta.is_dir() {
        fs::remove_dir_all(absolute).await?;
    } else {
        fs::remove_file(absolute).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn create_directory(
    State(state): State<AppState>,
    Json(payload): Json<CreateDirectoryRequest>,
) -> ApiResult<StatusCode> {
    let absolute = resolve_data_path(&state, &payload.path)?;
    fs::create_dir_all(absolute).await?;
    Ok(StatusCode::CREATED)
}

async fn get_settings(State(state): State<AppState>) -> ApiResult<Json<Settings>> {
    Ok(Json(read_settings(&state).await?))
}

async fn save_settings(
    State(state): State<AppState>,
    Json(settings): Json<Settings>,
) -> ApiResult<Json<Settings>> {
    write_json(&state.settings_path, &settings).await?;
    Ok(Json(settings))
}

async fn managed_installation_info(
    State(state): State<AppState>,
) -> ApiResult<Json<ManagedInstallationInfo>> {
    let settings = read_settings(&state).await?;
    let project_dir = project_dir(&state, &settings).await?;
    let install_dir = project_dir.join(esphome::MANAGED_INSTALL_DIR);
    let executable_path = PathBuf::from(esphome::managed_install_esphome_path(&project_dir));
    let install_dir_exists = fs::try_exists(&install_dir).await?;
    let executable_exists = fs::try_exists(&executable_path).await?;
    let status = if executable_exists {
        ManagedInstallationStatus::Installed
    } else if install_dir_exists {
        ManagedInstallationStatus::Incomplete
    } else {
        ManagedInstallationStatus::NotInstalled
    };
    let version = if executable_exists {
        esphome::read_managed_install_version(&executable_path).await
    } else {
        None
    };
    Ok(Json(ManagedInstallationInfo {
        status,
        version,
        install_dir_exists,
        executable_exists,
        install_dir: install_dir.to_string_lossy().to_string(),
        executable_path: executable_path.to_string_lossy().to_string(),
    }))
}

async fn run_compile(
    State(state): State<AppState>,
    Json(payload): Json<RunRequest>,
) -> ApiResult<Json<JobMeta>> {
    start_job(
        state,
        JobKind::Compile,
        payload.device_path,
        vec!["compile".into()],
    )
    .await
    .map(Json)
}

async fn run_ota(
    State(state): State<AppState>,
    Json(payload): Json<RunRequest>,
) -> ApiResult<Json<JobMeta>> {
    start_job(
        state,
        JobKind::Ota,
        payload.device_path,
        vec!["upload".into(), "--device".into(), "OTA".into()],
    )
    .await
    .map(Json)
}

async fn run_publish(
    State(state): State<AppState>,
    Json(payload): Json<RunRequest>,
) -> ApiResult<Json<JobMeta>> {
    start_publish_job(state, payload.device_path)
        .await
        .map(Json)
}

async fn run_logs(
    State(state): State<AppState>,
    Json(payload): Json<LogsRequest>,
) -> ApiResult<Json<JobMeta>> {
    let device_path = normalize_user_path(&payload.device_path);
    {
        let jobs = state.jobs.read().await;
        if let Some(job) = jobs.values().find(|job| {
            job.meta.kind == JobKind::Logs
                && job.meta.status == JobStatus::Running
                && job.meta.device_path == device_path
        }) {
            return Ok(Json(job.meta.clone()));
        }
    }

    let mut args = vec!["logs".into(), "--device".into(), "OTA".into()];
    args.extend(payload.extra_args);
    start_job(state, JobKind::Logs, device_path, args)
        .await
        .map(Json)
}

async fn run_install_esphome(State(state): State<AppState>) -> ApiResult<Json<JobMeta>> {
    start_install_job(state).await.map(Json)
}

async fn start_ui_update(State(state): State<AppState>) -> ApiResult<Json<UiUpdateResponse>> {
    let current_executable =
        std::env::current_exe().context("could not determine the current executable")?;
    let asset_name = update_asset_name()?;
    let release = fetch_latest_release().await?;
    let binary = release
        .assets
        .iter()
        .find(|asset| asset.name == asset_name)
        .ok_or_else(|| {
            ApiError::service_unavailable(format!(
                "release {} has no {asset_name} asset",
                release.tag_name
            ))
        })?;
    let checksum = release
        .assets
        .iter()
        .find(|asset| asset.name == "SHA256SUMS")
        .ok_or_else(|| ApiError::service_unavailable("release has no SHA256SUMS asset"))?;

    let client = reqwest::Client::builder()
        .user_agent("esphome-ui")
        .build()
        .context("could not create update client")?;
    let checksum_manifest = client
        .get(&checksum.browser_download_url)
        .send()
        .await
        .context("could not download release checksums")?
        .error_for_status()
        .context("could not download release checksums")?
        .text()
        .await
        .context("could not read release checksums")?;
    let expected_checksum =
        checksum_for_asset(&checksum_manifest, &asset_name).ok_or_else(|| {
            ApiError::service_unavailable(format!("release checksums do not list {asset_name}"))
        })?;
    let bytes = client
        .get(&binary.browser_download_url)
        .send()
        .await
        .context("could not download the update")?
        .error_for_status()
        .context("could not download the update")?
        .bytes()
        .await
        .context("could not read the update")?;
    let actual_checksum = format!("{:x}", Sha256::digest(&bytes));
    if !actual_checksum.eq_ignore_ascii_case(expected_checksum) {
        return Err(ApiError::service_unavailable(
            "downloaded update did not match its SHA-256 checksum",
        ));
    }

    let staged_executable = update_staging_path(&current_executable)?;
    fs::write(&staged_executable, &bytes)
        .await
        .context("could not write the downloaded update beside the current executable")?;
    std::fs::set_permissions(
        &staged_executable,
        std::fs::metadata(&current_executable)
            .context("could not read the current executable permissions")?
            .permissions(),
    )
    .context("could not set the downloaded update permissions")?;
    if let Err(error) = StdCommand::new(&current_executable)
        .arg("--apply-update")
        .arg(&staged_executable)
        .arg("--target-executable")
        .arg(&current_executable)
        .args(restart_arguments(&state.launch_args))
        .spawn()
    {
        let _ = fs::remove_file(&staged_executable).await;
        return Err(error)
            .context("could not start the update helper")
            .map_err(ApiError::from);
    }

    tokio::spawn(async {
        tokio::time::sleep(Duration::from_millis(750)).await;
        std::process::exit(0);
    });
    Ok(Json(UiUpdateResponse {
        version: release.tag_name,
    }))
}

async fn fetch_latest_release() -> ApiResult<GithubRelease> {
    reqwest::Client::builder()
        .user_agent("esphome-ui")
        .build()
        .context("could not create update client")?
        .get(format!(
            "https://api.github.com/repos/{UPDATE_REPOSITORY}/releases/tags/{UPDATE_RELEASE_TAG}"
        ))
        .send()
        .await
        .context("could not contact GitHub")?
        .error_for_status()
        .context("could not load the latest release")?
        .json()
        .await
        .context("could not read the latest release")
        .map_err(ApiError::from)
}

fn update_asset_name() -> ApiResult<&'static str> {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    return Ok("esphome-ui-windows-x86_64.exe");
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    return Ok("esphome-ui-linux-x86_64");
    #[allow(unreachable_code)]
    Err(ApiError::service_unavailable(
        "UI updates are currently available only for Windows and Linux x86_64 binaries",
    ))
}

fn checksum_for_asset<'a>(manifest: &'a str, asset_name: &str) -> Option<&'a str> {
    manifest.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let checksum = parts.next()?;
        let filename = parts.next()?.trim_start_matches('*');
        let basename = filename.rsplit(['/', '\\']).next()?;
        (basename == asset_name).then_some(checksum)
    })
}

fn update_staging_path(current_executable: &Path) -> ApiResult<PathBuf> {
    let filename = current_executable
        .file_name()
        .context("current executable has no file name")?
        .to_string_lossy();
    Ok(current_executable.with_file_name(format!("{filename}.update")))
}

fn restart_arguments(args: &Args) -> Vec<OsString> {
    let mut values = vec![
        "--host".into(),
        args.host.clone().into(),
        "--port".into(),
        args.port.to_string().into(),
        "--config-dir".into(),
        args.config_dir.clone().into_os_string(),
    ];
    if let Some(frontend_dist) = &args.frontend_dist {
        values.push("--frontend-dist".into());
        values.push(frontend_dist.clone().into_os_string());
    }
    values
}

fn apply_update(staged_executable: &Path, target_executable: &Path, args: &Args) -> Result<()> {
    for _ in 0..120 {
        match std::fs::rename(staged_executable, target_executable) {
            Ok(()) => {
                StdCommand::new(target_executable)
                    .args(restart_arguments(args))
                    .spawn()
                    .context("could not restart ESPHome UI after updating")?;
                return Ok(());
            }
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(250)),
        }
    }
    Err(anyhow!(
        "could not replace the current executable with the downloaded update"
    ))
}

async fn list_jobs(State(state): State<AppState>) -> ApiResult<Json<Vec<JobMeta>>> {
    let jobs = state.jobs.read().await;
    let mut metas: Vec<_> = jobs.values().map(|job| job.meta.clone()).collect();
    metas.sort_by(|a, b| b.started_at.cmp(&a.started_at));
    Ok(Json(metas))
}

async fn cancel_job(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<Uuid>,
) -> ApiResult<Json<JobMeta>> {
    let job = {
        let jobs = state.jobs.read().await;
        jobs.get(&id)
            .cloned()
            .ok_or_else(|| ApiError::not_found("job not found"))?
    };
    if matches!(job.meta.status, JobStatus::Running) {
        let _ = job.cancel_sender.send(());
    }
    Ok(Json(job.meta))
}

async fn job_events(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<Uuid>,
    Query(query): Query<SinceQuery>,
) -> ApiResult<Sse<impl Stream<Item = Result<Event, axum::Error>>>> {
    let job = {
        let jobs = state.jobs.read().await;
        jobs.get(&id)
            .cloned()
            .ok_or_else(|| ApiError::not_found("job not found"))?
    };
    let since = query.since.unwrap_or(0);
    let history = job.events.read().await.clone();
    let historical = futures::stream::iter(
        history
            .into_iter()
            .filter(move |event| event.sequence >= since)
            .map(|event| Ok(Event::default().event("line").json_data(event).unwrap())),
    );
    let live = BroadcastStream::new(job.sender.subscribe()).filter_map(move |event| {
        let event = event.ok()?;
        if event.sequence < since {
            return None;
        }
        Some(Ok(Event::default().event("line").json_data(event).unwrap()))
    });
    Ok(Sse::new(historical.chain(live)).keep_alive(KeepAlive::default()))
}

async fn download_firmware(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> ApiResult<Response> {
    let device_path = query
        .get("devicePath")
        .ok_or_else(|| ApiError::bad_request("missing devicePath"))?;
    let project_dir = project_dir(&state, &read_settings(&state).await?).await?;
    let config = resolve_data_path(&state, device_path)?;
    let stem = config
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| ApiError::bad_request("invalid devicePath"))?;
    let build_dir = project_dir.join(".esphome").join("build").join(stem);
    let artifact = query
        .get("artifact")
        .map(String::as_str)
        .unwrap_or("factory");
    let firmware = find_firmware_artifact(&build_dir, artifact)?
        .ok_or_else(|| ApiError::not_found("firmware artifact not found"))?;
    let bytes = fs::read(&firmware).await?;
    let filename = firmware_download_name(&firmware, stem);
    let mut response = Body::from(bytes).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")).unwrap(),
    );
    Ok(response)
}

fn find_firmware_artifact(build_dir: &Path, artifact: &str) -> ApiResult<Option<PathBuf>> {
    let preferred_names: &[&str] = match artifact {
        "factory" => &[
            "firmware.factory.bin",
            "firmware.factory.uf2",
            "firmware.bin",
        ],
        "ota" => &["firmware.ota.bin", "firmware.bin"],
        _ => return Err(ApiError::bad_request("invalid firmware artifact")),
    };
    let mut candidates = Vec::new();
    for entry in WalkDir::new(build_dir).into_iter().filter_map(Result::ok) {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let Some(filename) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if let Some(priority) = preferred_names.iter().position(|name| filename == *name) {
            candidates.push((priority, path.to_path_buf()));
        }
    }
    candidates.sort_by(|(left_priority, left_path), (right_priority, right_path)| {
        left_priority
            .cmp(right_priority)
            .then_with(|| left_path.cmp(right_path))
    });
    Ok(candidates.into_iter().next().map(|(_, path)| path))
}

fn firmware_download_name(firmware: &Path, device_name: &str) -> String {
    match firmware.file_name().and_then(|s| s.to_str()) {
        Some("firmware.factory.bin") => format!("{device_name}.factory.bin"),
        Some("firmware.factory.uf2") | Some("firmware.uf2") => {
            format!("{device_name}.factory.uf2")
        }
        Some("firmware.ota.bin") => format!("{device_name}.ota.bin"),
        Some("firmware.bin") => format!("{device_name}.bin"),
        Some(filename) => filename.to_string(),
        None => "firmware.bin".to_string(),
    }
}

async fn read_publish_shell_command(config_path: &Path) -> Result<Option<String>> {
    let text = fs::read_to_string(config_path).await?;
    Ok(text.lines().filter_map(parse_publish_directive).last())
}

fn parse_publish_directive(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    let comment = trimmed.strip_prefix('#')?.trim_start();
    let value = comment.strip_prefix("esphome-ui.publish_shell_command:")?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

fn shell_command(command: &str) -> (OsString, Vec<String>) {
    if cfg!(windows) {
        (
            OsString::from("cmd"),
            vec!["/C".to_string(), command.to_string()],
        )
    } else {
        (
            OsString::from("sh"),
            vec!["-c".to_string(), command.to_string()],
        )
    }
}

async fn start_job(
    state: AppState,
    kind: JobKind,
    device_path: String,
    esphome_args: Vec<String>,
) -> ApiResult<JobMeta> {
    let settings = read_settings(&state).await?;
    let project_dir = project_dir(&state, &settings).await?;
    let config_path = resolve_data_path(&state, &device_path)?;
    let config_arg = relative_slash(&project_dir, &config_path)
        .unwrap_or_else(|_| config_path.to_string_lossy().replace('\\', "/"));
    let id = Uuid::new_v4();
    let meta = JobMeta {
        id,
        kind,
        device_path: normalize_user_path(&device_path),
        status: JobStatus::Running,
        started_at: Utc::now(),
        finished_at: None,
        exit_code: None,
    };
    let (sender, _) = broadcast::channel(512);
    let (cancel_sender, cancel_receiver) = broadcast::channel(1);
    let events = Arc::new(RwLock::new(Vec::new()));
    let handle = JobHandle {
        meta: meta.clone(),
        sender: sender.clone(),
        events: events.clone(),
        cancel_sender,
    };
    state.jobs.write().await.insert(id, handle);

    tokio::spawn(async move {
        let result = run_process(
            &settings,
            &project_dir,
            &config_arg,
            esphome_args,
            sender.clone(),
            events.clone(),
            cancel_receiver,
        )
        .await;
        finish_job(&state, id, result, sender, events).await;
    });

    Ok(meta)
}

async fn start_publish_job(state: AppState, device_path: String) -> ApiResult<JobMeta> {
    let settings = read_settings(&state).await?;
    let project_dir = project_dir(&state, &settings).await?;
    let config_path = resolve_data_path(&state, &device_path)?;
    let config_arg = relative_slash(&project_dir, &config_path)
        .unwrap_or_else(|_| config_path.to_string_lossy().replace('\\', "/"));
    let command = read_publish_shell_command(&config_path)
        .await?
        .ok_or_else(|| {
            ApiError::bad_request("missing # esphome-ui.publish_shell_command directive")
        })?;

    let id = Uuid::new_v4();
    let meta = JobMeta {
        id,
        kind: JobKind::Publish,
        device_path: normalize_user_path(&device_path),
        status: JobStatus::Running,
        started_at: Utc::now(),
        finished_at: None,
        exit_code: None,
    };
    let (sender, _) = broadcast::channel(512);
    let (cancel_sender, cancel_receiver) = broadcast::channel(1);
    let events = Arc::new(RwLock::new(Vec::new()));
    let handle = JobHandle {
        meta: meta.clone(),
        sender: sender.clone(),
        events: events.clone(),
        cancel_sender,
    };
    state.jobs.write().await.insert(id, handle);

    tokio::spawn(async move {
        let result = run_publish_process(
            &settings,
            &project_dir,
            &config_path,
            &config_arg,
            &command,
            sender.clone(),
            events.clone(),
            cancel_receiver,
        )
        .await;
        finish_job(&state, id, result, sender, events).await;
    });

    Ok(meta)
}

async fn start_install_job(state: AppState) -> ApiResult<JobMeta> {
    let settings = read_settings(&state).await?;
    let project_dir = project_dir(&state, &settings).await?;
    let id = Uuid::new_v4();
    let meta = JobMeta {
        id,
        kind: JobKind::Install,
        device_path: "ESPHome installation".to_string(),
        status: JobStatus::Running,
        started_at: Utc::now(),
        finished_at: None,
        exit_code: None,
    };
    let (sender, _) = broadcast::channel(512);
    let (cancel_sender, cancel_receiver) = broadcast::channel(1);
    let events = Arc::new(RwLock::new(Vec::new()));
    let handle = JobHandle {
        meta: meta.clone(),
        sender: sender.clone(),
        events: events.clone(),
        cancel_sender,
    };
    state.jobs.write().await.insert(id, handle);

    tokio::spawn(async move {
        let result = install_managed_esphome(
            &project_dir,
            sender.clone(),
            events.clone(),
            cancel_receiver,
        )
        .await;
        let mut jobs = state.jobs.write().await;
        if let Some(job) = jobs.get_mut(&id) {
            job.meta.finished_at = Some(Utc::now());
            match result {
                Ok(()) => {
                    job.meta.exit_code = Some(0);
                    job.meta.status = JobStatus::Succeeded;
                }
                Err(error) => {
                    let sequence =
                        push_event(&sender, &events, OutputStream::System, error.to_string()).await;
                    tracing::warn!(job_id = %id, sequence, "managed install failed");
                    job.meta.status = JobStatus::Failed;
                    job.meta.exit_code = None;
                }
            }
        }
    });

    Ok(meta)
}

async fn finish_job(
    state: &AppState,
    id: Uuid,
    result: Result<ProcessExit>,
    sender: broadcast::Sender<JobEvent>,
    events: Arc<RwLock<Vec<JobEvent>>>,
) {
    let mut jobs = state.jobs.write().await;
    if let Some(job) = jobs.get_mut(&id) {
        job.meta.finished_at = Some(Utc::now());
        match result {
            Ok(ProcessExit::Exited(code)) => {
                job.meta.exit_code = code;
                job.meta.status = if code == Some(0) {
                    JobStatus::Succeeded
                } else {
                    JobStatus::Failed
                };
            }
            Ok(ProcessExit::Canceled(code)) => {
                job.meta.exit_code = code;
                job.meta.status = JobStatus::Canceled;
            }
            Err(error) => {
                let sequence =
                    push_event(&sender, &events, OutputStream::System, error.to_string()).await;
                tracing::warn!(job_id = %id, sequence, "job failed before process exit");
                job.meta.status = JobStatus::Failed;
                job.meta.exit_code = None;
            }
        }
    }
}

async fn run_process(
    settings: &Settings,
    project_dir: &Path,
    config_arg: &str,
    esphome_args: Vec<String>,
    sender: broadcast::Sender<JobEvent>,
    events: Arc<RwLock<Vec<JobEvent>>>,
    mut cancel: broadcast::Receiver<()>,
) -> Result<ProcessExit> {
    let (program, args) = esphome::build_command(
        &settings.invocation,
        project_dir,
        esphome_args,
        Some(config_arg),
    )?;
    run_command(program, args, project_dir, sender, events, &mut cancel).await
}

async fn run_publish_process(
    settings: &Settings,
    project_dir: &Path,
    config_path: &Path,
    config_arg: &str,
    publish_command: &str,
    sender: broadcast::Sender<JobEvent>,
    events: Arc<RwLock<Vec<JobEvent>>>,
    mut cancel: broadcast::Receiver<()>,
) -> Result<ProcessExit> {
    let compile_exit = run_process(
        settings,
        project_dir,
        config_arg,
        vec!["compile".into()],
        sender.clone(),
        events.clone(),
        cancel.resubscribe(),
    )
    .await?;
    if !matches!(compile_exit, ProcessExit::Exited(Some(0))) {
        return Ok(compile_exit);
    }

    let stem = config_path
        .file_stem()
        .and_then(|s| s.to_str())
        .context("invalid device path")?;
    let build_dir = project_dir.join(".esphome").join("build").join(stem);
    let firmware = find_firmware_artifact(&build_dir, "ota")
        .map_err(|error| anyhow!(error.message))?
        .or(find_firmware_artifact(&build_dir, "factory")
            .map_err(|error| anyhow!(error.message))?)
        .ok_or_else(|| anyhow!("firmware artifact not found after compile"))?;
    let publish_env = read_publish_environment(config_path, settings, project_dir)
        .await
        .unwrap_or_default();
    let mut env = HashMap::new();
    if let Some(device_name) = publish_env.device_name {
        env.insert("ESPHOME_DEVICE_NAME".to_string(), device_name);
    }
    env.insert(
        "ESPHOME_FIRMWARE_BIN".to_string(),
        firmware.to_string_lossy().to_string(),
    );
    if let Some(broker) = publish_env.mqtt_broker {
        env.insert("ESPHOME_MQTT_BROKER".to_string(), broker);
    }
    if let Some(port) = publish_env.mqtt_port {
        env.insert("ESPHOME_MQTT_PORT".to_string(), port.to_string());
    }
    if let Some(username) = publish_env.mqtt_username {
        env.insert("ESPHOME_MQTT_USERNAME".to_string(), username);
    }
    if let Some(password) = publish_env.mqtt_password {
        env.insert("ESPHOME_MQTT_PASSWORD".to_string(), password);
    }
    if let Some(topic_prefix) = publish_env.mqtt_topic_prefix {
        env.insert("ESPHOME_MQTT_TOPIC_PREFIX".to_string(), topic_prefix);
    }

    let (program, args) = shell_command(publish_command);
    run_command_with_env(program, args, project_dir, env, sender, events, &mut cancel).await
}

async fn run_command(
    program: OsString,
    args: Vec<String>,
    working_dir: &Path,
    sender: broadcast::Sender<JobEvent>,
    events: Arc<RwLock<Vec<JobEvent>>>,
    cancel: &mut broadcast::Receiver<()>,
) -> Result<ProcessExit> {
    run_command_with_env(
        program,
        args,
        working_dir,
        HashMap::new(),
        sender,
        events,
        cancel,
    )
    .await
}

async fn run_command_with_env(
    program: OsString,
    args: Vec<String>,
    working_dir: &Path,
    env: HashMap<String, String>,
    sender: broadcast::Sender<JobEvent>,
    events: Arc<RwLock<Vec<JobEvent>>>,
    cancel: &mut broadcast::Receiver<()>,
) -> Result<ProcessExit> {
    push_event(
        &sender,
        &events,
        OutputStream::System,
        format!("$ {} {}", program.to_string_lossy(), args.join(" ")),
    )
    .await;
    let mut child = Command::new(program)
        .args(args)
        .envs(env)
        .current_dir(working_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("failed to start command")?;

    let stdout = child.stdout.take().context("stdout unavailable")?;
    let stderr = child.stderr.take().context("stderr unavailable")?;
    let stdout_task = stream_lines(stdout, OutputStream::Stdout, sender.clone(), events.clone());
    let stderr_task = stream_lines(stderr, OutputStream::Stderr, sender.clone(), events.clone());
    let canceled = tokio::select! {
        status = child.wait() => {
            let status = status.context("failed to wait for ESPHome command")?;
            stdout_task.await??;
            stderr_task.await??;
            push_event(
                &sender,
                &events,
                OutputStream::System,
                format!("process exited with {status}"),
            )
            .await;
            return Ok(ProcessExit::Exited(status.code()));
        }
        _ = cancel.recv() => true,
    };

    if canceled {
        let _ = child.kill().await;
    }
    let status = child
        .wait()
        .await
        .context("failed to wait for canceled ESPHome command")?;
    stdout_task.await??;
    stderr_task.await??;
    push_event(
        &sender,
        &events,
        OutputStream::System,
        format!("process canceled with {status}"),
    )
    .await;
    Ok(ProcessExit::Canceled(status.code()))
}

async fn install_managed_esphome(
    project_dir: &Path,
    sender: broadcast::Sender<JobEvent>,
    events: Arc<RwLock<Vec<JobEvent>>>,
    mut cancel: broadcast::Receiver<()>,
) -> Result<()> {
    let install_dir = project_dir.join(esphome::MANAGED_INSTALL_DIR);
    fs::create_dir_all(project_dir).await?;

    let python = OsString::from("python");
    if !install_dir.exists() {
        let code = run_command(
            python.clone(),
            vec![
                "-m".into(),
                "venv".into(),
                install_dir.to_string_lossy().to_string(),
            ],
            project_dir,
            sender.clone(),
            events.clone(),
            &mut cancel,
        )
        .await?;
        ensure_success(code, "failed to create Python virtual environment")?;
    }

    let pip = esphome::managed_install_python_path(&install_dir);
    let code = run_command(
        pip,
        vec![
            "-m".into(),
            "pip".into(),
            "install".into(),
            "--upgrade".into(),
            "pip".into(),
            "esphome".into(),
        ],
        project_dir,
        sender,
        events,
        &mut cancel,
    )
    .await?;
    ensure_success(code, "failed to install ESPHome")?;
    Ok(())
}

fn ensure_success(exit: ProcessExit, message: &str) -> Result<()> {
    if matches!(exit, ProcessExit::Exited(Some(0))) {
        return Ok(());
    }
    Err(anyhow!("{message}"))
}

fn stream_lines<R>(
    reader: R,
    stream: OutputStream,
    sender: broadcast::Sender<JobEvent>,
    events: Arc<RwLock<Vec<JobEvent>>>,
) -> tokio::task::JoinHandle<Result<()>>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        while let Some(line) = lines.next_line().await? {
            push_event(&sender, &events, stream.clone(), line).await;
        }
        Ok(())
    })
}

async fn push_event(
    sender: &broadcast::Sender<JobEvent>,
    events: &Arc<RwLock<Vec<JobEvent>>>,
    stream: OutputStream,
    line: String,
) -> usize {
    let mut history = events.write().await;
    let sequence = history.len();
    let event = JobEvent {
        sequence,
        timestamp: Utc::now(),
        stream,
        line,
    };
    history.push(event.clone());
    if history.len() > 2_000 {
        let overflow = history.len() - 2_000;
        history.drain(0..overflow);
    }
    let _ = sender.send(event);
    sequence
}

async fn list_tree(root: PathBuf) -> ApiResult<Vec<FileEntry>> {
    let mut entries = Vec::new();
    for entry in WalkDir::new(&root)
        .min_depth(1)
        .into_iter()
        .filter_entry(|entry| !is_hidden_config_name(entry.file_name()))
        .filter_map(Result::ok)
    {
        let meta = fs::metadata(entry.path()).await?;
        entries.push(FileEntry {
            name: entry.file_name().to_string_lossy().to_string(),
            path: relative_slash(&root, entry.path())?,
            kind: if meta.is_dir() {
                EntryKind::Directory
            } else {
                EntryKind::File
            },
            size: meta.is_file().then_some(meta.len()),
            modified: meta.modified().ok().map(DateTime::<Utc>::from),
        });
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(entries)
}

fn is_hidden_config_name(file_name: &std::ffi::OsStr) -> bool {
    matches!(file_name.to_str(), Some(UI_METADATA_FILE))
}

async fn project_dir(state: &AppState, settings: &Settings) -> Result<PathBuf> {
    if let Some(path) = &settings.project_dir {
        if !path.trim().is_empty() {
            let path = absolute_path(Path::new(path))?;
            fs::create_dir_all(&path).await?;
            return Ok(path);
        }
    }
    Ok(state.data_dir.clone())
}

fn absolute_path(path: &Path) -> Result<PathBuf> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    Ok(std::env::current_dir()?.join(path))
}

async fn read_settings(state: &AppState) -> Result<Settings> {
    let text = fs::read_to_string(&state.settings_path)
        .await
        .unwrap_or_default();
    Ok(serde_json::from_str(&text).unwrap_or_default())
}

async fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).await?;
    }
    fs::write(path, serde_json::to_vec_pretty(value)?).await?;
    Ok(())
}

fn resolve_data_path(state: &AppState, path: &str) -> ApiResult<PathBuf> {
    let normalized = normalize_user_path(path);
    if normalized.contains("..") || normalized.starts_with('/') || normalized.contains(':') {
        return Err(ApiError::bad_request(
            "path must be relative to data directory",
        ));
    }
    Ok(state.data_dir.join(normalized))
}

fn normalize_user_path(path: &str) -> String {
    path.replace('\\', "/").trim_start_matches('/').to_string()
}

fn relative_slash(root: &Path, path: &Path) -> Result<String> {
    Ok(path
        .strip_prefix(root)?
        .to_string_lossy()
        .replace('\\', "/"))
}

impl From<SaveFileRequest> for FileContent {
    fn from(value: SaveFileRequest) -> Self {
        Self {
            path: normalize_user_path(&value.path),
            content: value.content,
        }
    }
}

type ApiResult<T> = Result<T, ApiError>;

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }

    fn service_unavailable(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: message.into(),
        }
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: message.into(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(serde_json::json!({ "error": self.message })),
        )
            .into_response()
    }
}

impl<E> From<E> for ApiError
where
    E: Into<anyhow::Error>,
{
    fn from(error: E) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: error.into().to_string(),
        }
    }
}
