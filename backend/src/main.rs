use std::{
    collections::hash_map::DefaultHasher,
    collections::HashMap,
    ffi::OsString,
    hash::{Hash, Hasher},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Stdio,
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
#[cfg(feature = "embed-frontend")]
use rust_embed::RustEmbed;
use serde::{Deserialize, Serialize};
use tokio::{
    fs,
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::{broadcast, RwLock, Semaphore},
    time::{timeout, Duration},
};
use tokio_stream::{wrappers::BroadcastStream, StreamExt};
use tower_http::{cors::CorsLayer, services::ServeDir, trace::TraceLayer};
use uuid::Uuid;
use walkdir::WalkDir;

const UI_METADATA_FILE: &str = ".esphome-ui";
const LEGACY_SETTINGS_FILE: &str = "settings.json";
const MANAGED_INSTALL_DIR: &str = ".esphome-installation";
const UI_CACHE_DIR: &str = ".esphome-ui-cache";
const SCHEMA_HOST: &str = "https://schema.esphome.io";
const SCHEMA_ADAPTER_VERSION: &str = "schema-esphome-io-v1";
const DEVICE_METADATA_CONCURRENCY: usize = 4;
const DEVICE_METADATA_STREAM_INTERVAL: Duration = Duration::from_secs(5);

#[derive(RustEmbed)]
#[cfg(feature = "embed-frontend")]
#[folder = "../frontend/dist"]
struct EmbeddedFrontend;

#[derive(Parser, Debug)]
struct Args {
    #[arg(long, env = "ESPHOME_UI_HOST", default_value = "127.0.0.1")]
    host: String,
    #[arg(long, env = "ESPHOME_UI_PORT", default_value_t = 6053)]
    port: u16,
    #[arg(long, env = "ESPHOME_UI_DATA_DIR", default_value = "config")]
    data_dir: PathBuf,
    #[arg(long, env = "ESPHOME_UI_FRONTEND_DIST")]
    frontend_dist: Option<PathBuf>,
}

#[derive(Clone)]
struct AppState {
    data_dir: PathBuf,
    settings_path: PathBuf,
    jobs: Arc<RwLock<HashMap<Uuid, JobHandle>>>,
    device_metadata_permits: Arc<Semaphore>,
}

#[derive(Clone)]
struct JobHandle {
    meta: JobMeta,
    sender: broadcast::Sender<JobEvent>,
    events: Arc<RwLock<Vec<JobEvent>>>,
    cancel_sender: broadcast::Sender<()>,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EspHomeMetadata {
    name: Option<String>,
    platform: Option<String>,
    esphome_version: Option<String>,
    online: Option<DeviceOnlineStatus>,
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
    Fallback,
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
    invocation: InvocationSettings,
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
            invocation: InvocationSettings::LocalBinary {
                executable: "esphome".into(),
            },
            project_dir: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
enum InvocationSettings {
    LocalBinary {
        executable: String,
    },
    ManagedInstallation,
    PythonModule {
        python: String,
    },
    Docker {
        image: String,
        extra_args: Vec<String>,
    },
    Custom {
        command_template: String,
    },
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
    initialize_config_dir(&args.data_dir).await?;
    let data_dir = absolute_path(&args.data_dir)?;

    let state = AppState {
        settings_path: data_dir.join(UI_METADATA_FILE),
        data_dir,
        jobs: Arc::new(RwLock::new(HashMap::new())),
        device_metadata_permits: Arc::new(Semaphore::new(DEVICE_METADATA_CONCURRENCY)),
    };

    migrate_legacy_settings(&state.data_dir, &state.settings_path).await?;
    if !state.settings_path.exists() {
        write_json(&state.settings_path, &Settings::default()).await?;
    }

    let api = Router::new()
        .route("/health", get(|| async { "ok" }))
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
    let requested = esphome_invocation_version(settings, project_dir)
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

async fn esphome_invocation_version(settings: &Settings, project_dir: &Path) -> Option<String> {
    let (program, args) = build_version_command(settings, project_dir).ok()?;
    let output = timeout(
        Duration::from_secs(5),
        Command::new(program)
            .args(args)
            .current_dir(project_dir)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = if output.stdout.is_empty() {
        String::from_utf8_lossy(&output.stderr).to_string()
    } else {
        String::from_utf8_lossy(&output.stdout).to_string()
    };
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(ToOwned::to_owned)
}

fn build_version_command(
    settings: &Settings,
    project_dir: &Path,
) -> ApiResult<(OsString, Vec<String>)> {
    match &settings.invocation {
        InvocationSettings::LocalBinary { executable } => {
            Ok((OsString::from(executable), vec!["version".into()]))
        }
        InvocationSettings::ManagedInstallation => {
            Ok((managed_install_esphome(project_dir), vec!["version".into()]))
        }
        InvocationSettings::PythonModule { python } => Ok((
            OsString::from(python),
            vec!["-m".into(), "esphome".into(), "version".into()],
        )),
        InvocationSettings::Docker { image, extra_args } => {
            let mut args = vec!["run".into(), "--rm".into()];
            args.extend(extra_args.clone());
            args.push(image.clone());
            args.push("version".into());
            Ok((OsString::from("docker"), args))
        }
        InvocationSettings::Custom { .. } => Err(ApiError::service_unavailable(
            "editor schema extraction is unavailable for custom ESPHome commands",
        )),
    }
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
    read_device_metadata(&absolute, &settings, &project_dir)
        .await
        .map_err(ApiError::from)
}

async fn device_metadata_stream(
    State(state): State<AppState>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_device_metadata_stream(state, socket))
}

async fn handle_device_metadata_stream(state: AppState, mut socket: WebSocket) {
    let Some(Ok(Message::Text(text))) = socket.recv().await else {
        return;
    };
    let Ok(request) = serde_json::from_str::<DeviceMetadataStreamRequest>(&text) else {
        let _ = socket
            .send(Message::Text(r#"{"error":"invalid request"}"#.into()))
            .await;
        return;
    };
    let paths = request
        .paths
        .into_iter()
        .filter(|path| !path.trim().is_empty())
        .collect::<Vec<_>>();
    if paths.is_empty() {
        return;
    }

    loop {
        let results = futures::stream::iter(paths.clone().into_iter().map(|path| {
            let state = state.clone();
            async move {
                let result = load_device_metadata_for_path(&state, &path).await;
                (path, result)
            }
        }));
        let mut results = futures::StreamExt::buffer_unordered(results, paths.len());

        while let Some((path, result)) = futures::StreamExt::next(&mut results).await {
            match result {
                Ok(metadata) => {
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
        tokio::select! {
            _ = tokio::time::sleep(DEVICE_METADATA_STREAM_INTERVAL) => {}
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
        read_device_metadata_fallback(path).await.ok()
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
        Some(".esphome") | Some(MANAGED_INSTALL_DIR) | Some(UI_CACHE_DIR)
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
    path: &Path,
    settings: &Settings,
    project_dir: &Path,
) -> Result<DeviceMetadata> {
    if let Some(metadata) = read_device_metadata_from_esphome(path, settings, project_dir).await {
        return Ok(DeviceMetadata {
            name: metadata.name.or_else(|| {
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .map(str::to_string)
            }),
            platform: metadata.platform,
            esphome_version: metadata.esphome_version,
            metadata_source: DeviceMetadataSource::EspHome,
            online: metadata.online.unwrap_or(DeviceOnlineStatus::Unknown),
            update_available: metadata.update_available,
        });
    }

    read_device_metadata_fallback(path).await
}

async fn read_device_metadata_fallback(_path: &Path) -> Result<DeviceMetadata> {
    Ok(DeviceMetadata {
        name: None,
        platform: None,
        esphome_version: None,
        metadata_source: DeviceMetadataSource::Fallback,
        online: DeviceOnlineStatus::Unknown,
        update_available: None,
    })
}

async fn read_device_metadata_from_esphome(
    path: &Path,
    settings: &Settings,
    project_dir: &Path,
) -> Option<EspHomeMetadata> {
    let managed_python = managed_install_python(&project_dir.join(MANAGED_INSTALL_DIR));
    let managed_python_path = PathBuf::from(&managed_python);
    let python = if managed_python_path.exists() {
        managed_python
    } else if let InvocationSettings::PythonModule { python } = &settings.invocation {
        OsString::from(python)
    } else {
        return None;
    };

    let script = r#"
import json
import subprocess
import sys
from ipaddress import ip_address
from pathlib import Path

from esphome import const
from esphome.config import read_config
from esphome.core import CORE

def read_storage(config_path):
    filename = Path(config_path).name
    storage_path = Path.cwd() / ".esphome" / "storage" / f"{filename}.json"
    try:
        with storage_path.open("r", encoding="utf-8") as handle:
            return json.load(handle)
    except Exception:
        return None

def is_mdns_address(address):
    if not address:
        return False
    address = str(address).strip()
    try:
        ip_address(address)
        return False
    except ValueError:
        pass
    return "." not in address or address.rstrip(".").endswith(".local")

async def ping_address(address):
    if not address:
        return False
    address = str(address).strip().rstrip(".")
    command = ["ping", "-n", "1", "-w", "1000", address] if sys.platform == "win32" else ["ping", "-c", "1", "-W", "1", address]
    try:
        process = await asyncio.create_subprocess_exec(
            *command,
            stdout=asyncio.subprocess.DEVNULL,
            stderr=asyncio.subprocess.DEVNULL,
        )
        await asyncio.wait_for(process.wait(), timeout=2.0)
        return process.returncode == 0
    except Exception:
        return False

async def resolve_lan_status(address):
    if not address:
        return "unknown"
    try:
        from esphome.zeroconf import AsyncEsphomeZeroconf
        aiozc = AsyncEsphomeZeroconf()
        try:
            if is_mdns_address(address):
                addresses = await aiozc.async_resolve_host(str(address).strip(), timeout=3.0)
                if addresses:
                    return "online"
        finally:
            await aiozc.async_close()
    except Exception:
        pass
    return "online" if await ping_address(address) else "offline"

target_platforms = ("esp32", "esp8266", "rp2040", "bk72xx", "rtl87xx", "libretiny", "host", "ln882x", "nrf52")

CORE.config_path = Path(sys.argv[1])
config = read_config({}, skip_external_update=True)
user_config = getattr(config, "user_config", None) or config
esphome = user_config.get("esphome", {}) if isinstance(user_config, dict) else {}
storage = read_storage(sys.argv[1])
platform = next((key for key in target_platforms if key in user_config), None) if isinstance(user_config, dict) else None
address = None
node_name = esphome.get("name") if isinstance(esphome, dict) else None
if isinstance(storage, dict):
    address = storage.get("address")
try:
    address = address or CORE.address
except Exception:
    address = f"{node_name}.local" if node_name else None

import asyncio
built_version = storage.get("esphome_version") if isinstance(storage, dict) else None
current_version = const.__version__
online = asyncio.run(resolve_lan_status(address))
update_available = built_version != current_version if built_version else None
print("ESPHOME_UI_METADATA=" + json.dumps({
    "name": node_name,
    "platform": platform,
    "esphomeVersion": built_version,
    "online": online,
    "updateAvailable": update_available,
}))
"#;

    let output = timeout(
        Duration::from_secs(8),
        Command::new(python)
            .arg("-c")
            .arg(script)
            .arg(path)
            .current_dir(project_dir)
            .output(),
    )
    .await
    .ok()?
    .ok()?;

    if !output.status.success() {
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("ESPHOME_UI_METADATA="))
        .and_then(|line| serde_json::from_str(line).ok())
}

async fn read_publish_environment(
    path: &Path,
    settings: &Settings,
    project_dir: &Path,
) -> Option<PublishEnvironment> {
    let managed_python = managed_install_python(&project_dir.join(MANAGED_INSTALL_DIR));
    let managed_python_path = PathBuf::from(&managed_python);
    let python = if managed_python_path.exists() {
        managed_python
    } else if let InvocationSettings::PythonModule { python } = &settings.invocation {
        OsString::from(python)
    } else {
        return None;
    };

    let script = r#"
import json
import sys
from pathlib import Path

from esphome.config import read_config
from esphome.core import CORE

CORE.config_path = Path(sys.argv[1])
config = read_config({}, skip_external_update=True)
user_config = getattr(config, "user_config", None) or config
esphome = user_config.get("esphome", {}) if isinstance(user_config, dict) else {}
mqtt = user_config.get("mqtt", {}) if isinstance(user_config, dict) else {}

def string_value(value):
    if value is None:
        return None
    return str(value)

print("ESPHOME_UI_PUBLISH_ENV=" + json.dumps({
    "deviceName": esphome.get("name") if isinstance(esphome, dict) else None,
    "mqttBroker": string_value(mqtt.get("broker")) if isinstance(mqtt, dict) else None,
    "mqttPort": mqtt.get("port") if isinstance(mqtt, dict) else None,
    "mqttUsername": string_value(mqtt.get("username")) if isinstance(mqtt, dict) else None,
    "mqttPassword": string_value(mqtt.get("password")) if isinstance(mqtt, dict) else None,
    "mqttTopicPrefix": string_value(mqtt.get("topic_prefix")) if isinstance(mqtt, dict) else None,
}))
"#;

    let output = timeout(
        Duration::from_secs(8),
        Command::new(python)
            .arg("-c")
            .arg(script)
            .arg(path)
            .current_dir(project_dir)
            .output(),
    )
    .await
    .ok()?
    .ok()?;

    if !output.status.success() {
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("ESPHOME_UI_PUBLISH_ENV="))
        .and_then(|line| serde_json::from_str(line).ok())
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
    let install_dir = project_dir.join(MANAGED_INSTALL_DIR);
    let executable_path = PathBuf::from(managed_install_esphome(&project_dir));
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
        managed_install_version(&executable_path).await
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
    start_publish_job(state, payload.device_path).await.map(Json)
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
        .ok_or_else(|| ApiError::bad_request("missing # esphome-ui.publish_shell_command directive"))?;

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
    let (program, args) = build_command(settings, project_dir, config_arg, esphome_args)?;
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
        .or(find_firmware_artifact(&build_dir, "factory").map_err(|error| anyhow!(error.message))?)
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
    let install_dir = project_dir.join(MANAGED_INSTALL_DIR);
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

    let pip = managed_install_python(&install_dir);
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

fn build_command(
    settings: &Settings,
    project_dir: &Path,
    config_arg: &str,
    mut esphome_args: Vec<String>,
) -> Result<(OsString, Vec<String>)> {
    esphome_args.push(config_arg.into());
    match &settings.invocation {
        InvocationSettings::LocalBinary { executable } => {
            Ok((OsString::from(executable), esphome_args))
        }
        InvocationSettings::ManagedInstallation => {
            Ok((managed_install_esphome(project_dir), esphome_args))
        }
        InvocationSettings::PythonModule { python } => {
            let mut args = vec!["-m".into(), "esphome".into()];
            args.extend(esphome_args);
            Ok((OsString::from(python), args))
        }
        InvocationSettings::Docker { image, extra_args } => {
            let mut args = vec![
                "run".into(),
                "--rm".into(),
                "-v".into(),
                format!("{}:/config", project_dir.display()),
                "-w".into(),
                "/config".into(),
            ];
            args.extend(extra_args.clone());
            args.push(image.clone());
            args.extend(esphome_args);
            Ok((OsString::from("docker"), args))
        }
        InvocationSettings::Custom { command_template } => {
            let command = command_template
                .replace("{project_dir}", &project_dir.to_string_lossy())
                .replace("{config}", config_arg)
                .replace(
                    "{args}",
                    &esphome_args[..esphome_args.len().saturating_sub(1)].join(" "),
                );
            let parts =
                shell_words::split(&command).context("failed to parse custom command template")?;
            let (program, args) = parts
                .split_first()
                .ok_or_else(|| anyhow!("custom command template is empty"))?;
            Ok((OsString::from(program), args.to_vec()))
        }
    }
}

fn managed_install_esphome(project_dir: &Path) -> OsString {
    let install_dir = project_dir.join(MANAGED_INSTALL_DIR);
    if cfg!(windows) {
        install_dir
            .join("Scripts")
            .join("esphome.exe")
            .into_os_string()
    } else {
        install_dir.join("bin").join("esphome").into_os_string()
    }
}

fn managed_install_python(install_dir: &Path) -> OsString {
    if cfg!(windows) {
        install_dir
            .join("Scripts")
            .join("python.exe")
            .into_os_string()
    } else {
        install_dir.join("bin").join("python").into_os_string()
    }
}

async fn managed_install_version(executable_path: &Path) -> Option<String> {
    let output = timeout(
        Duration::from_secs(3),
        Command::new(executable_path).arg("version").output(),
    )
    .await
    .ok()?
    .ok()?;

    let text = if output.stdout.is_empty() {
        String::from_utf8_lossy(&output.stderr).to_string()
    } else {
        String::from_utf8_lossy(&output.stdout).to_string()
    };
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(ToOwned::to_owned)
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
