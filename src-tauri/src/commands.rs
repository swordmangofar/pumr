use crate::agent::{self, TurnDeps, TurnRequest};
use crate::config::{self, Settings};
use crate::db::{Db, NewMessage};
use crate::debug_log;
use crate::error::{AppError, Result};
use crate::git::{self, language_for, ShadowRepo};
use crate::mcp::McpManager;
use crate::mentions;
use crate::models::{
    Attachment, CommandRule, CompactResult, EndpointInfo, EventSink, FileChange, FileDiff,
    GitBlameLine, GitCommit, GitCommitDetail, GitHunkDiff, GitInfo, GitRefs, GitStatus,
    McpToolGrant, Mention, Message, ModelInfo, PermissionDecision, ProcessInfo, Project,
    ProjectRule, ProviderInfo, ProviderStatus, QuestionAnswer, RoutedEvent, RunningTurns, Session,
    SideAnswer, SideAnswerEvent, SpendStats, SpendSummary, StreamEvent, WorkspaceEntry,
    WorkspaceFile, WorkspaceSymbol,
};
use crate::permissions::{CommandScopeKind, CommandScopeOption, FileIgnoreConfig};
use crate::providers::catalog::{self, ProviderDef, ProviderKind};
use crate::providers::openrouter::{apply_data_policies, DataPolicies, OpenRouterClient};
use crate::providers::{compat, ChatChunk, ChatMessage, LlmClient, PromptCache};
use crate::state::{AppState, SendClaim, SwappableSink};
use crate::terminal::TerminalEvent;
use crate::tools::ToolRuntime;
use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::ipc::Channel;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;

const DEFAULT_SESSION_TITLE: &str = "New session";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevertResult {
    pub prompt: String,
    pub restored_files: Vec<String>,
}

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> Settings {
    state.settings()
}

#[tauri::command]
pub fn get_default_system_prompts() -> config::DefaultSystemPrompts {
    config::default_system_prompts()
}

#[tauri::command]
pub fn get_default_modes() -> Vec<config::Mode> {
    config::default_modes()
}

#[tauri::command]
pub fn save_settings(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    settings: Settings,
) -> Result<Settings> {
    validate_base_url(&settings.model.openrouter_base_url).map_err(AppError::msg)?;
    for provider in settings.model.providers.values() {
        validate_base_url(&provider.base_url).map_err(AppError::msg)?;
    }
    let mut settings = settings;
    keep_key_flags(&mut settings, &state.settings());
    keep_granted(&mut settings, &state.settings());
    drop_default_providers(&mut settings);
    crate::memory::tidy_entries(&mut settings.memory.memories);
    config::save_settings(&state.settings_path, &settings)?;
    state.power.set_enabled(settings.interface.keep_awake);
    crate::window::apply(&app, &settings.window);
    crate::app_icon::apply(&app, &settings.appearance.logo);
    state.set_settings(settings.clone());
    Ok(settings)
}

/// A remembered approval for an MCP tool, a folder whose sensitive files
/// commands may use and a folder trusted on `PATH` come from a prompt the
/// user answered: saving the settings may drop one and never adds one.
fn keep_granted(settings: &mut Settings, current: &Settings) {
    let tools = &current.permissions.mcp_tool_grants;
    settings
        .permissions
        .mcp_tool_grants
        .retain(|grant| tools.contains(grant));
    let folders = &current.permissions.secret_folders;
    settings
        .permissions
        .secret_folders
        .retain(|folder| folders.contains(folder));
    let folders = &current.permissions.path_folders;
    settings
        .permissions
        .path_folders
        .retain(|folder| folders.contains(folder));
}

/// The provider key is sent to whatever host this URL points at, so require
/// https except for local gateways.
fn validate_base_url(url: &str) -> std::result::Result<(), String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let parsed =
        reqwest::Url::parse(trimmed).map_err(|_| "The base URL is not a valid URL.".to_string())?;
    match parsed.scheme() {
        "https" => Ok(()),
        "http" => {
            // IPv6 hosts come back in brackets ("[::1]").
            let host = parsed.host_str().unwrap_or("");
            let loopback = host == "localhost"
                || host
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback());
            if loopback {
                Ok(())
            } else {
                Err("The base URL must use https (http is only allowed for localhost).".to_string())
            }
        }
        _ => Err("The base URL must use https.".to_string()),
    }
}

/// Temporarily releases (or re-applies) the global window-toggle shortcut while
/// the settings recorder listens for a new combination.
#[tauri::command]
pub fn suspend_window_shortcut(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    suspended: bool,
) -> Result<()> {
    if suspended {
        crate::window::suspend(&app);
    } else {
        // Only the shortcut: a zoom being previewed in the settings is not
        // saved yet and must not jump back.
        crate::window::apply_shortcut(&app, &state.settings().window);
    }
    Ok(())
}

/// What the sandbox around the agent's commands can do on this machine, for
/// the settings.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxSupport {
    /// Whether commands can be confined at all.
    pub files: bool,
    /// Whether the network can be closed for them as well.
    pub network: bool,
}

#[tauri::command]
pub fn get_sandbox_support() -> SandboxSupport {
    let support = crate::sandbox::support();
    SandboxSupport {
        files: support.files,
        network: support.network,
    }
}

/// How the window can be summoned on this desktop: the command line that
/// toggles it, whether a system-wide shortcut works here at all, and why the
/// one in the settings could not be registered.
#[tauri::command]
pub fn get_window_control() -> crate::control::WindowControl {
    crate::control::window_control()
}

/// Whether the webview paints without GPU compositing, which the interface
/// answers with cheaper effects (see [`crate::rendering::software`]).
#[tauri::command]
pub fn is_software_rendered() -> bool {
    crate::rendering::software()
}

/// Whether the webview blurs what lies in front of a `backdrop-filter` into
/// its backdrop, which the interface answers by leaving the panel blur out
/// (see [`crate::rendering::leaky_backdrop`]).
#[tauri::command]
pub fn has_leaky_backdrop() -> bool {
    crate::rendering::leaky_backdrop()
}

/// Applies an interface zoom to the webview, e.g. while previewing it in the
/// settings. The backend applies it so platform corrections stay in one place.
#[tauri::command]
pub fn set_interface_zoom(app: tauri::AppHandle, zoom: f64) {
    crate::window::apply_zoom(&app, zoom);
}

fn keyed_provider(provider: &str) -> Result<&'static ProviderDef> {
    catalog::provider(provider)
        .filter(|def| def.needs_key())
        .ok_or_else(|| AppError::msg(format!("Unknown provider: {provider}")))
}

#[tauri::command]
pub fn set_api_key(state: State<'_, AppState>, provider: String, key: String) -> Result<()> {
    let def = keyed_provider(&provider)?;
    let key = key.trim();
    if key.is_empty() {
        return Err(AppError::msg("The API key is empty."));
    }
    config::set_api_key(def.id, key)?;
    mark_key_stored(&state, def, true)
}

#[tauri::command]
pub fn delete_api_key(state: State<'_, AppState>, provider: String) -> Result<()> {
    let def = keyed_provider(&provider)?;
    config::delete_api_key(def.id)?;
    mark_key_stored(&state, def, false)
}

/// Notes in the settings (never the key) which providers have a stored key,
/// so only those are looked up in the keychain.
fn mark_key_stored(state: &AppState, def: &ProviderDef, stored: bool) -> Result<()> {
    let mut settings = state.settings();
    let entry = settings
        .model
        .providers
        .entry(def.id.to_string())
        .or_default();
    if entry.key_stored == stored {
        return Ok(());
    }
    entry.key_stored = stored;
    save_provider_settings(state, settings).map(|_| ())
}

fn save_provider_settings(state: &AppState, mut settings: Settings) -> Result<Settings> {
    drop_default_providers(&mut settings);
    config::save_settings(&state.settings_path, &settings)?;
    state.set_settings(settings.clone());
    Ok(settings)
}

/// Which providers have a stored key is only known here (`set_api_key`,
/// `delete_api_key`), so settings saved from a page whose copy predates a
/// key change must not flip it back.
fn keep_key_flags(settings: &mut Settings, current: &Settings) {
    let stored = |id: &str| {
        current
            .model
            .providers
            .get(id)
            .is_some_and(|entry| entry.key_stored)
    };
    for (id, entry) in settings.model.providers.iter_mut() {
        entry.key_stored = stored(id);
    }
    for id in current.model.providers.keys().filter(|id| stored(id)) {
        settings
            .model
            .providers
            .entry(id.clone())
            .or_default()
            .key_stored = true;
    }
}

/// An entry with nothing but defaults says nothing; keep the file tidy.
fn drop_default_providers(settings: &mut Settings) {
    settings
        .model
        .providers
        .retain(|_, entry| *entry != config::ProviderSettings::default());
}

#[tauri::command]
pub fn has_api_key(provider: String) -> Result<bool> {
    config::has_api_key(keyed_provider(&provider)?.id)
}

/// Every provider pumr knows (built in and from models.dev), with whether it
/// is set up and usable.
#[tauri::command]
pub async fn list_llm_providers(state: State<'_, AppState>) -> Result<Vec<ProviderStatus>> {
    state.load_catalog().await;
    let client = state.llm();
    let errors = state.model_errors();
    Ok(catalog::providers()
        .into_iter()
        .map(|def| {
            let has_key = client.has_key(def);
            let enabled = client.settings.provider_enabled(def);
            ProviderStatus {
                id: def.id.to_string(),
                name: def.name.to_string(),
                local: def.local,
                popular: def.popular,
                has_key,
                enabled,
                connected: enabled && (has_key || !def.needs_key()),
                base_url: client.settings.provider_base_url(def),
                default_base_url: def.default_base_url.to_string(),
                key_placeholder: def.key_placeholder.to_string(),
                keys_url: def.keys_url.to_string(),
                error: errors.get(def.id).cloned(),
            }
        })
        .collect())
}

/// Changes a provider's base URL (empty restores the default) or whether its
/// models are listed. Saved right away, like its key.
#[tauri::command]
pub fn update_provider(
    state: State<'_, AppState>,
    provider: String,
    base_url: Option<String>,
    enabled: Option<bool>,
) -> Result<Settings> {
    let def = catalog::provider(&provider)
        .ok_or_else(|| AppError::msg(format!("Unknown provider: {provider}")))?;
    let mut settings = state.settings();
    let model = &mut settings.model;
    if let Some(url) = base_url {
        let url = url.trim().trim_end_matches('/').to_string();
        validate_base_url(&url).map_err(AppError::msg)?;
        if def.kind == ProviderKind::OpenRouter {
            model.openrouter_base_url = if url.is_empty() {
                def.default_base_url.to_string()
            } else {
                url
            };
        } else {
            model
                .providers
                .entry(def.id.to_string())
                .or_default()
                .base_url = url;
        }
    }
    if let Some(enabled) = enabled {
        model
            .providers
            .entry(def.id.to_string())
            .or_default()
            .enabled = Some(enabled);
    }
    save_provider_settings(&state, settings)
}

/// A direct provider's answer to "which models do you have".
enum DirectModels {
    /// Complete entries (Anthropic's list describes its models).
    Ready(Vec<ModelInfo>),
    /// Bare ids, completed from the OpenRouter catalog.
    Listed(Vec<compat::ListedModel>),
}

async fn list_direct_models(client: &LlmClient, def: &'static ProviderDef) -> Result<DirectModels> {
    let key = client.keys.get(def).unwrap_or_default();
    let listed = match def.kind {
        ProviderKind::Anthropic => client
            .anthropic(def)
            .list_models(&key)
            .await
            .map(DirectModels::Ready),
        _ => client
            .compat(def)
            .list_models(&key)
            .await
            .map(DirectModels::Listed),
    };
    // Some compatible APIs have no model list; models.dev knows their models.
    match listed {
        Err(error) if is_missing_endpoint(&error) => {
            match catalog::current().known_models(def.id) {
                Some(known) if !known.is_empty() => {
                    Ok(DirectModels::Listed(compat::listed_from_known(known)))
                }
                _ => Err(error),
            }
        }
        other => other,
    }
}

fn is_missing_endpoint(error: &AppError) -> bool {
    let text = error.to_string();
    text.contains("error (404)") || text.contains("error (405)")
}

/// The models of every connected provider: direct providers first, in
/// catalog order, then OpenRouter's. One failing provider does not hide the
/// others; its error is reported by `list_llm_providers`.
#[tauri::command]
pub async fn list_models(
    state: State<'_, AppState>,
    refresh: Option<bool>,
) -> Result<Vec<ModelInfo>> {
    if !refresh.unwrap_or(false) {
        if let Some(models) = state.cached_models() {
            return Ok(models);
        }
    }
    state.load_catalog().await;
    let client = state.llm();
    let connected: Vec<&'static ProviderDef> = catalog::providers()
        .into_iter()
        .filter(|def| client.connected(def))
        .collect();
    let openrouter = catalog::openrouter();
    let openrouter_key = client.keys.get(openrouter).unwrap_or_default();
    // The OpenRouter catalog is public and also prices the direct models.
    let catalog_request = client.openrouter();
    let (catalog_models, direct) = tokio::join!(
        catalog_request.list_models(&openrouter_key),
        futures_util::future::join_all(
            connected
                .iter()
                .filter(|def| def.kind != ProviderKind::OpenRouter)
                .map(|def| {
                    let client = client.clone();
                    async move { (*def, list_direct_models(&client, def).await) }
                })
        )
    );

    let mut errors = std::collections::HashMap::new();
    let openrouter_connected = connected.iter().any(|def| def.id == openrouter.id);
    let catalog_models = match catalog_models {
        Ok(models) => models,
        Err(error) => {
            if openrouter_connected {
                errors.insert(openrouter.id.to_string(), error.to_string());
            }
            Vec::new()
        }
    };
    let known = catalog::current();
    let mut models = Vec::new();
    let mut meta = std::collections::HashMap::new();
    for (def, result) in direct {
        match result {
            Ok(DirectModels::Ready(list)) => {
                let (list, list_meta) =
                    compat::complete_models(def, list, known.known_models(def.id));
                models.extend(list);
                meta.extend(list_meta);
            }
            Ok(DirectModels::Listed(list)) => {
                let (list, list_meta) =
                    compat::build_models(def, &list, &catalog_models, known.known_models(def.id));
                models.extend(list);
                meta.extend(list_meta);
            }
            Err(error) => {
                errors.insert(def.id.to_string(), error.to_string());
            }
        }
    }
    if openrouter_connected {
        models.extend(catalog_models);
    }
    state.set_direct_meta(meta);
    let first_error = errors.values().next().cloned();
    state.set_model_errors(errors);
    if models.is_empty() {
        if let Some(error) = first_error {
            return Err(AppError::msg(error));
        }
    }
    state.cache_models(models.clone());
    Ok(models)
}

#[tauri::command]
pub async fn list_endpoints(
    state: State<'_, AppState>,
    model_id: String,
    refresh: Option<bool>,
) -> Result<Vec<EndpointInfo>> {
    // Direct models have exactly one endpoint: their provider's API.
    if catalog::provider_of(&model_id).kind != ProviderKind::OpenRouter {
        return Ok(Vec::new());
    }
    if !refresh.unwrap_or(false) {
        if let Some(endpoints) = state.cached_endpoints(&model_id) {
            return Ok(endpoints);
        }
    }
    let api_key = config::get_api_key(catalog::OPENROUTER)?.unwrap_or_default();
    let provider = state.provider();
    let (endpoints, policies) = tokio::join!(
        provider.list_endpoints(&api_key, &model_id),
        data_policies(&state, &provider, refresh.unwrap_or(false)),
    );
    let mut endpoints = endpoints?;
    if let Some(policies) = policies {
        apply_data_policies(&mut endpoints, &policies);
    }
    state.cache_endpoints(&model_id, endpoints.clone());
    Ok(endpoints)
}

/// What each provider does with prompts, fetched once and again on a refresh.
/// A failed fetch keeps what was known before, which may be nothing.
async fn data_policies(
    state: &AppState,
    provider: &OpenRouterClient,
    refresh: bool,
) -> Option<DataPolicies> {
    let cached = state.cached_data_policies();
    if cached.is_some() && !refresh {
        return cached;
    }
    match provider.list_data_policies().await {
        Some(policies) => {
            state.cache_data_policies(policies.clone());
            Some(policies)
        }
        None => cached,
    }
}

#[tauri::command]
pub async fn list_providers(
    state: State<'_, AppState>,
    refresh: Option<bool>,
) -> Result<Vec<ProviderInfo>> {
    if !refresh.unwrap_or(false) {
        if let Some(providers) = state.cached_providers() {
            return Ok(providers);
        }
    }
    let api_key = config::get_api_key(catalog::OPENROUTER)?.unwrap_or_default();
    let providers = state.provider().list_providers(&api_key).await?;
    state.cache_providers(providers.clone());
    Ok(providers)
}

#[tauri::command]
pub fn list_projects(state: State<'_, AppState>) -> Result<Vec<Project>> {
    state.db.list_projects()
}

#[tauri::command]
pub fn add_project(state: State<'_, AppState>, path: String) -> Result<Project> {
    let path_buf = std::path::PathBuf::from(&path);
    if !path_buf.is_dir() {
        return Err(AppError::msg(format!("Not a directory: {path}")));
    }
    let canonical = path_buf.canonicalize().unwrap_or(path_buf);
    state.db.upsert_project(&canonical.to_string_lossy())
}

/// How long deleting waits for stopped turns to unwind, so they do not write
/// into sessions that are already gone.
const STOP_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// Stops the turns, processes, prompts and MCP servers of sessions that are
/// about to be deleted, forgets their chat grants, waits (briefly) until the
/// stopped turns have finished, and deletes their scratch folders.
async fn stop_for_deletion(state: &AppState, session_ids: &[String]) {
    let finished = state.stop_sessions(session_ids);
    for id in session_ids {
        state.permissions.clear_session(id);
    }
    let all_finished = async {
        for token in finished {
            token.cancelled().await;
        }
    };
    if tokio::time::timeout(STOP_GRACE, all_finished)
        .await
        .is_err()
    {
        log::warn!("a stopped turn was still running when its session was deleted");
    }
    for id in session_ids {
        state.permissions.remove_scratch_dir(id);
        state.files.forget(id);
    }
}

#[tauri::command]
pub async fn remove_project(state: State<'_, AppState>, project_id: String) -> Result<()> {
    let session_ids = state.db.project_session_ids(&project_id)?;
    stop_for_deletion(&state, &session_ids).await;
    if let Ok(project) = state.db.get_project(&project_id) {
        state
            .permissions
            .set_project_environment(Path::new(&project.path), Vec::new());
    }
    state.db.remove_project(&project_id)?;
    // The shadow repository keeps a copy of every snapshot; nothing refers to
    // it once the project is gone.
    if let Err(error) = git::remove_shadow(&state.data_dir, &project_id) {
        log::warn!("could not remove shadow repository of {project_id}: {error}");
    }
    Ok(())
}

#[tauri::command]
pub fn update_project(
    state: State<'_, AppState>,
    project_id: String,
    color: Option<String>,
    icon: Option<String>,
    icon_image: Option<String>,
) -> Result<Project> {
    state.db.update_project_appearance(
        &project_id,
        color.as_deref(),
        icon.as_deref(),
        icon_image.as_deref(),
    )
}

/// Sets the variables every command of the project starts with: one
/// `NAME=value` per line, as a shell profile would set them (see
/// `crate::project_env`). An empty text takes them away. They apply to the
/// next command, also in a turn that is already running.
#[tauri::command]
pub fn set_project_environment(
    state: State<'_, AppState>,
    project_id: String,
    environment: String,
) -> Result<Project> {
    apply_project_environment(&state, &project_id, &environment)
}

fn apply_project_environment(
    state: &AppState,
    project_id: &str,
    environment: &str,
) -> Result<Project> {
    // Text that cannot be read is not stored: nothing would come of it.
    let variables = crate::project_env::resolve_for_commands(environment)
        .map_err(|problem| AppError::msg(problem.to_string()))?;
    let text = environment.trim();
    let project = state
        .db
        .update_project_environment(project_id, (!text.is_empty()).then_some(text))?;
    state
        .permissions
        .set_project_environment(Path::new(&project.path), variables);
    Ok(project)
}

#[tauri::command]
pub fn list_sessions(
    state: State<'_, AppState>,
    project_id: String,
    include_archived: Option<bool>,
) -> Result<Vec<Session>> {
    state
        .db
        .list_sessions(&project_id, include_archived.unwrap_or(false))
}

#[tauri::command]
pub fn list_sub_sessions(state: State<'_, AppState>, session_id: String) -> Result<Vec<Session>> {
    state.db.list_sub_sessions(&session_id)
}

#[tauri::command]
pub fn list_sub_sessions_for_project(
    state: State<'_, AppState>,
    project_id: String,
) -> Result<Vec<Session>> {
    state.db.list_sub_sessions_for_project(&project_id)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub fn create_session(
    state: State<'_, AppState>,
    project_id: String,
    title: Option<String>,
    model: Option<String>,
    reasoning_effort: Option<String>,
    provider: Option<String>,
    system_prompt: Option<String>,
    mode_id: Option<String>,
) -> Result<Session> {
    state.db.touch_project(&project_id)?;
    state.db.create_session(
        &project_id,
        title.as_deref().unwrap_or(DEFAULT_SESSION_TITLE),
        model.as_deref(),
        reasoning_effort.as_deref(),
        provider.as_deref(),
        system_prompt.as_deref(),
        mode_id.as_deref(),
    )
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub fn update_session(
    state: State<'_, AppState>,
    session_id: String,
    title: Option<String>,
    model: Option<String>,
    reasoning_effort: Option<String>,
    provider: Option<String>,
    system_prompt: Option<String>,
    mode_id: Option<String>,
    project_id: Option<String>,
) -> Result<Session> {
    if let Some(project_id) = project_id.as_deref() {
        state.db.touch_project(project_id)?;
    }
    state.db.update_session(
        &session_id,
        title.as_deref(),
        model.as_deref(),
        reasoning_effort.as_deref(),
        provider.as_deref(),
        system_prompt.as_deref(),
        mode_id.as_deref(),
        project_id.as_deref(),
    )
}

#[tauri::command]
pub fn set_session_auto_continue(
    state: State<'_, AppState>,
    session_id: String,
    auto_continue: bool,
) -> Result<Session> {
    state
        .db
        .set_session_auto_continue(&session_id, auto_continue)
}

#[tauri::command]
pub fn archive_session(
    state: State<'_, AppState>,
    session_id: String,
    archived: bool,
) -> Result<Session> {
    if archived {
        // Subagent sessions below the chat can run turns of their own.
        state.stop_sessions(&state.db.session_tree(&session_id)?);
    }
    state.db.set_session_archived(&session_id, archived)
}

/// Deletes a chat with its subagent sessions, after stopping everything that
/// still runs for any of them: otherwise the model call, tool batch and
/// subagents of a running turn would carry on (and keep costing money) with
/// no chat left to show them.
#[tauri::command]
pub async fn delete_session(state: State<'_, AppState>, session_id: String) -> Result<()> {
    let session_ids = state.db.session_tree(&session_id)?;
    stop_for_deletion(&state, &session_ids).await;
    state.db.delete_session(&session_id)
}

#[tauri::command]
pub fn list_messages(state: State<'_, AppState>, session_id: String) -> Result<Vec<Message>> {
    state.db.list_messages(&session_id)
}

#[tauri::command]
pub async fn get_spend(
    state: State<'_, AppState>,
    session_id: Option<String>,
) -> Result<SpendSummary> {
    let mut summary = state.db.spend(session_id.as_deref())?;
    if let Some(info) = state.key_info().await {
        if let Some(limit) = info.limit {
            summary.budget_usd = limit;
            summary.remaining_usd = info.limit_remaining.map(|remaining| remaining.max(0.0));
        }
    }
    Ok(summary)
}

#[tauri::command]
pub fn get_spend_stats(
    state: State<'_, AppState>,
    from_ms: i64,
    to_ms: i64,
    bucket: Option<String>,
) -> Result<SpendStats> {
    let bucket = bucket.as_deref().unwrap_or("day");
    state.db.spend_stats(from_ms, to_ms, bucket)
}

#[tauri::command]
pub fn stop_generation(state: State<'_, AppState>, session_id: String) {
    state.stop_session(&session_id);
}

/// Chat turns that are still running and the prompts they wait on, for a
/// webview that reloaded mid-turn and lost the channels streaming them.
#[tauri::command]
pub fn list_running_turns(state: State<'_, AppState>) -> RunningTurns {
    RunningTurns {
        session_ids: state.running_turns(),
        permissions: state.broker.pending_requests(),
        questions: state.questions.pending_requests(),
        model_choices: state.model_choices.pending_requests(),
    }
}

/// Streams a running turn's events, and the prompts it still waits on, to
/// `channel` instead of the channel `send_message` was given. Like
/// `send_message`, it resolves once the turn has finished: `true` then, or
/// `false` right away when the session has no running turn. A repeated
/// delivery of `request_id` (see `send_message`) leaves the turn's route alone.
#[tauri::command]
pub async fn attach_session(
    state: State<'_, AppState>,
    session_id: String,
    request_id: Option<String>,
    channel: Channel<RoutedEvent>,
) -> Result<bool> {
    let Some(turn) = state.attach_turn(&session_id, request_id.as_deref(), channel_sink(channel))
    else {
        return Ok(false);
    };
    turn.finished().await;
    Ok(true)
}

/// Adapts a webview channel to an [`EventSink`]. Send errors are ignored: a
/// channel whose page reloaded just drops the event.
fn channel_sink(channel: Channel<RoutedEvent>) -> EventSink {
    Arc::new(move |event: RoutedEvent| {
        let _ = channel.send(event);
    })
}

#[tauri::command]
pub fn discover_mcp_sources(
    state: State<'_, AppState>,
    folders: Vec<String>,
    disabled: Vec<String>,
    disabled_servers: Vec<crate::models::McpServerRef>,
    auto_discovery: bool,
) -> Vec<crate::models::McpCandidate> {
    crate::discovery::discover_mcp(
        &folders,
        &disabled,
        &disabled_servers,
        auto_discovery,
        &state.marketplace.installed_mcp_files(),
    )
}

#[tauri::command]
pub fn discover_skills(
    state: State<'_, AppState>,
    folders: Vec<String>,
    disabled: Vec<String>,
    disabled_items: Vec<crate::models::SkillRef>,
    auto_discovery: bool,
) -> Vec<crate::models::SkillCandidate> {
    crate::discovery::discover_skills(
        &folders,
        &disabled,
        &disabled_items,
        auto_discovery,
        &state.marketplace.installed_skill_dirs(),
    )
}

// ---------------------------------------------------------------------------
// MCP + skill marketplaces
// ---------------------------------------------------------------------------

/// Searches the official MCP registry for installable servers. The persisted
/// `marketplace_verified_only` setting is authoritative: when it is on, the
/// caller cannot lift the verified filter.
#[tauri::command]
pub async fn search_mcp_marketplace(
    state: State<'_, AppState>,
    query: Option<String>,
    limit: Option<u32>,
    include_unverified: Option<bool>,
) -> Result<Vec<crate::marketplace::MarketplaceServer>> {
    let include_unverified = resolve_include_unverified(state.inner(), include_unverified);
    state
        .marketplace
        .search_mcp(query.as_deref(), limit, include_unverified)
        .await
}

/// The webview may only widen the marketplace filter when the user has turned
/// the persisted "verified only" policy off. The setting wins otherwise.
fn resolve_include_unverified(state: &AppState, requested: Option<bool>) -> bool {
    requested.unwrap_or(false) && !state.settings().integrations.marketplace_verified_only
}

/// Browses the Build with Claude MCP directory (categories, stars, install
/// commands). Read-only: it never installs anything, it only returns metadata.
#[tauri::command]
pub async fn browse_mcp_directory(
    state: State<'_, AppState>,
    query: Option<String>,
    category: Option<String>,
    source: Option<String>,
    sort: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
) -> Result<crate::marketplace::DirectoryPage> {
    state
        .marketplace
        .browse_directory(
            query.as_deref(),
            category.as_deref(),
            source.as_deref(),
            sort.as_deref(),
            limit.unwrap_or(24),
            offset.unwrap_or(0),
        )
        .await
}

/// Lists curated and user-added skill marketplaces.
#[tauri::command]
pub fn list_skill_marketplaces(
    state: State<'_, AppState>,
) -> Result<Vec<crate::marketplace::SkillMarketplace>> {
    state.marketplace.list_marketplaces()
}

/// Adds a marketplace by URL, cloning it on first use.
#[tauri::command]
pub async fn add_skill_marketplace(
    state: State<'_, AppState>,
    url: String,
) -> Result<crate::marketplace::SkillMarketplace> {
    state.marketplace.add_marketplace(&url).await
}

#[tauri::command]
pub fn remove_skill_marketplace(state: State<'_, AppState>, url: String) -> Result<()> {
    state.marketplace.remove_marketplace(&url)
}

/// Installs a plugin's skills into the local skills directory. The persisted
/// `marketplace_verified_only` setting is authoritative: when it is on, the
/// caller cannot install from an unverified marketplace.
#[tauri::command]
pub async fn install_marketplace_skills(
    state: State<'_, AppState>,
    url: String,
    plugin: String,
    include_unverified: Option<bool>,
) -> Result<Vec<crate::marketplace::InstalledSkill>> {
    let include_unverified = resolve_include_unverified(state.inner(), include_unverified);
    state
        .marketplace
        .install_skills(&url, &plugin, include_unverified)
        .await
}

#[tauri::command]
pub fn list_installed_marketplace_skills(
    state: State<'_, AppState>,
) -> Result<Vec<crate::marketplace::InstalledSkill>> {
    state.marketplace.list_installed()
}

#[tauri::command]
pub fn uninstall_marketplace_skills(
    state: State<'_, AppState>,
    marketplace: String,
    skill: String,
) -> Result<()> {
    state.marketplace.uninstall_skills(&marketplace, &skill)
}

/// Names of the MCP servers installed into pumr's own config.
#[tauri::command]
pub fn list_installed_mcp_servers(state: State<'_, AppState>) -> Result<Vec<String>> {
    state.marketplace.list_installed_mcp()
}

/// Adds a server the user reviewed to pumr's MCP config. It is not started
/// here; connecting still needs the usual per-session approval.
#[tauri::command]
pub fn install_mcp_server(
    state: State<'_, AppState>,
    request: crate::marketplace::McpInstallRequest,
) -> Result<()> {
    state.marketplace.install_mcp(&request)
}

#[tauri::command]
pub fn uninstall_mcp_server(state: State<'_, AppState>, name: String) -> Result<()> {
    state.marketplace.uninstall_mcp(&name)
}

const MAX_WORKSPACE_ENTRIES: usize = 4000;

/// Lists files and directories in the project so the composer can offer
/// `@file` and `@directory` completions. Git-ignored paths are skipped.
#[tauri::command]
pub fn list_workspace_entries(
    state: State<'_, AppState>,
    project_id: String,
) -> Result<Vec<WorkspaceEntry>> {
    let project = state.db.get_project(&project_id)?;
    let root = PathBuf::from(&project.path);
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut entries: Vec<WorkspaceEntry> = Vec::new();
    let walker = WalkBuilder::new(&root).hidden(false).build();
    for entry in walker.flatten() {
        let path = entry.path();
        if path == root {
            continue;
        }
        if path
            .components()
            .any(|component| component.as_os_str() == ".git")
        {
            continue;
        }
        let Ok(relative) = path.strip_prefix(&root) else {
            continue;
        };
        let kind = if path.is_dir() { "directory" } else { "file" };
        entries.push(WorkspaceEntry {
            path: relative.to_string_lossy().replace('\\', "/"),
            kind: kind.to_string(),
        });
        if entries.len() >= MAX_WORKSPACE_ENTRIES {
            break;
        }
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(entries)
}

/// Lists the classes, functions and other names the project's source files
/// define, for the composer to complete while a prompt is typed.
#[tauri::command]
pub async fn list_workspace_symbols(
    state: State<'_, AppState>,
    project_id: String,
) -> Result<Vec<WorkspaceSymbol>> {
    let root = project_root(&state, &project_id)?;
    blocking(move || Ok(crate::symbols::scan(&root))).await
}

/// Reads a project file for the workspace viewer. The path must resolve inside
/// the project root. A file that is not text comes back marked as binary and
/// without content; one that does not exist yet opens empty.
#[tauri::command]
pub fn read_workspace_file(
    state: State<'_, AppState>,
    project_id: String,
    path: String,
) -> Result<WorkspaceFile> {
    let project = state.db.get_project(&project_id)?;
    read_project_file(Path::new(&project.path), &path)
}

fn read_project_file(root: &Path, path: &str) -> Result<WorkspaceFile> {
    let absolute = crate::permissions::resolve_inside_project(root, path)
        .ok_or_else(|| AppError::msg("path is outside the project"))?;
    let text = workspace_text(&absolute)?;
    Ok(WorkspaceFile {
        path: path.replace('\\', "/"),
        binary: text.is_none(),
        content: text.unwrap_or_default(),
        language: language_for(path).to_string(),
    })
}

/// Both reading and saving must agree about what the editor can represent.
/// A missing file starts empty. Other read errors must also prevent overwrites.
fn workspace_text(path: &Path) -> std::io::Result<Option<String>> {
    match std::fs::read(path) {
        Ok(bytes) if crate::git::is_binary(&bytes) => Ok(None),
        Ok(bytes) => Ok(String::from_utf8(bytes).ok()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Some(String::new())),
        Err(error) => Err(error),
    }
}

/// Writes a file edited in the workspace viewer. The path must resolve inside
/// the project root; missing parent directories are created. A file that is
/// not text is left as it is.
#[tauri::command]
pub fn write_workspace_file(
    state: State<'_, AppState>,
    project_id: String,
    path: String,
    content: String,
) -> Result<()> {
    let project = state.db.get_project(&project_id)?;
    write_project_file(Path::new(&project.path), &path, &content)
}

fn write_project_file(root: &Path, path: &str, content: &str) -> Result<()> {
    let absolute = crate::permissions::resolve_inside_project(root, path)
        .ok_or_else(|| AppError::msg("path is outside the project"))?;
    // The viewer was never given such a file's content, so whatever it sends
    // would replace bytes it has not seen.
    if workspace_text(&absolute)?.is_none() {
        return Err(AppError::msg(
            "This file is not text and cannot be saved from the editor.",
        ));
    }
    if let Some(parent) = absolute.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&absolute, content)?;
    Ok(())
}

fn select_command_rules(
    options: &[CommandScopeOption],
    submitted: Vec<CommandRule>,
) -> Vec<CommandRule> {
    let path_folders = select_path_folders(options, &submitted);
    let mut chosen = Vec::new();
    for rule in submitted {
        let rule = rule.trimmed();
        // A folder to trust on `PATH` is no rule for a command line.
        if !rule.value().is_empty()
            && options
                .iter()
                .any(|option| option.kind != CommandScopeKind::PathFolder && option.rule == rule)
            && !chosen.contains(&rule)
        {
            chosen.push(rule);
        }
    }
    // Missing segment selections use only backend-owned exact options, never
    // the display suggestion. An unscoped command offers its whole line as an
    // exact option, so allow and deny can both remember it without widening.
    //
    // A part that asked about `PATH` offers its folders in front of its exact
    // line. With one of them trusted the part no longer asks, so its line
    // needs no rule of its own.
    let mut trusted = false;
    for option in options {
        match option.kind {
            CommandScopeKind::PathFolder => {
                trusted |= path_folders
                    .iter()
                    .any(|folder| folder == option.rule.value());
            }
            CommandScopeKind::Exact => {
                let trusted = std::mem::take(&mut trusted);
                if let CommandRule::Exact(command) = &option.rule {
                    if !trusted
                        && !command.trim().is_empty()
                        && !crate::permissions::matches_rules(command, &chosen)
                    {
                        chosen.push(option.rule.clone());
                    }
                }
            }
            _ => trusted = false,
        }
    }
    chosen
}

/// The folders a remembering allow trusts on `PATH`: the submitted choices
/// that are one of the prompt's own `PathFolder` options, in the order the
/// prompt offered them.
fn select_path_folders(options: &[CommandScopeOption], submitted: &[CommandRule]) -> Vec<String> {
    let mut chosen: Vec<String> = Vec::new();
    for option in options {
        if option.kind == CommandScopeKind::PathFolder
            && submitted.iter().any(|rule| rule.trimmed() == option.rule)
            && !chosen.iter().any(|folder| folder == option.rule.value())
        {
            chosen.push(option.rule.value().to_string());
        }
    }
    chosen
}

fn command_rules_for_decision(
    pending: &crate::broker::PendingPrompt,
    decision: &str,
    submitted: Vec<CommandRule>,
) -> Vec<CommandRule> {
    if pending.kind != "command" {
        return Vec::new();
    }
    // Shell prompts carry a suggestion; MCP prompts do not. An unscoped shell
    // denial may remember the original command, but never a suggested glob.
    if decision == "deny_always"
        && pending.scope_options.is_empty()
        && pending.suggested_rule.is_some()
    {
        return pending
            .command
            .as_deref()
            .map(str::trim)
            .filter(|command| !command.is_empty())
            .map(|command| CommandRule::Exact(command.to_string()))
            .into_iter()
            .collect();
    }
    // Denying has no folder to trust: it remembers the line that asked.
    let submitted = if decision == "deny_always" {
        submitted
            .into_iter()
            .filter(|rule| {
                !pending.scope_options.iter().any(|option| {
                    option.kind == CommandScopeKind::PathFolder && option.rule == rule.trimmed()
                })
            })
            .collect()
    } else {
        submitted
    };
    select_command_rules(&pending.scope_options, submitted)
}

#[cfg(test)]
mod permission_rule_tests {
    use super::*;
    use crate::permissions::{evaluate_command, CommandDecision};

    fn options(command: &str) -> Vec<CommandScopeOption> {
        let CommandDecision::Ask { scope_options, .. } = evaluate_command(
            command,
            Path::new("/project"),
            Path::new("/project"),
            &[],
            &[],
            &[],
        ) else {
            panic!("expected command scopes");
        };
        scope_options
    }

    #[test]
    fn missing_selections_default_to_each_backend_exact_option() {
        let scopes = options("pnpm test '*' && node build.js");
        assert_eq!(
            select_command_rules(&scopes, vec![]),
            vec![
                CommandRule::Exact("pnpm test '*'".into()),
                CommandRule::Exact("node build.js".into()),
            ],
        );
        assert_eq!(
            select_command_rules(&scopes, vec![CommandRule::Glob("pnpm *".into())]),
            vec![
                CommandRule::Glob("pnpm *".into()),
                CommandRule::Exact("node build.js".into()),
            ],
        );
    }

    #[test]
    fn submitted_rule_must_match_backend_kind_and_value() {
        let scopes = options("pnpm test '*'");
        assert_eq!(
            select_command_rules(
                &scopes,
                vec![
                    CommandRule::Glob("pnpm test '*'".into()),
                    CommandRule::Glob("*".into()),
                    CommandRule::Exact("pnpm *".into()),
                ],
            ),
            vec![CommandRule::Exact("pnpm test '*'".into())],
        );
    }

    #[test]
    fn selections_deduplicate_by_typed_identity() {
        let scopes = options("pnpm *");
        let exact = CommandRule::Exact("pnpm *".into());
        let glob = CommandRule::Glob("pnpm *".into());
        assert_eq!(
            select_command_rules(&scopes, vec![exact.clone()]),
            vec![exact.clone()],
        );
        assert_eq!(
            select_command_rules(&scopes, vec![glob.clone()]),
            vec![glob.clone()],
        );
        assert_eq!(
            select_command_rules(&scopes, vec![exact.clone(), glob.clone(), exact.clone()]),
            vec![exact, glob],
        );
    }

    #[test]
    fn empty_scope_options_cannot_select_renderer_rules() {
        let scopes: Vec<CommandScopeOption> = Vec::new();
        assert!(select_command_rules(&scopes, vec![]).is_empty());
        assert!(select_command_rules(&scopes, vec![CommandRule::Glob("echo *".into())]).is_empty());
    }

    #[test]
    fn unscoped_shell_command_offers_only_its_exact_line() {
        let command = r#"echo "$(whoami)""#;
        let pending = crate::broker::PendingPrompt {
            kind: "command".into(),
            operation: crate::broker::PermissionOperation::Execute,
            command: Some(format!("  {command}  ")),
            folder: None,
            suggested_rule: Some("echo *".into()),
            scope_options: options(command),
            folders: Vec::new(),
            hosts: Vec::new(),
            mcp_tool: None,
            secret_folders: Vec::new(),
            url: None,
            session_id: "chat".into(),
            grant_session_id: "chat".into(),
        };
        // The only offered scope is the byte-identical whole line.
        assert_eq!(
            pending.scope_options,
            vec![CommandScopeOption {
                kind: CommandScopeKind::Exact,
                rule: CommandRule::Exact(command.into()),
            }],
        );
        // A submitted rule the backend did not offer is dropped; the exact
        // whole-line fallback is remembered for deny and allow alike.
        for decision in ["deny_always", "allow_always", "allow_session"] {
            assert_eq!(
                command_rules_for_decision(
                    &pending,
                    decision,
                    vec![CommandRule::Glob("echo *".into())],
                ),
                vec![CommandRule::Exact(command.into())],
            );
        }
        let denied = command_rules_for_decision(
            &pending,
            "deny_always",
            vec![CommandRule::Glob("*".into())],
        );
        assert!(matches!(
            evaluate_command(
                command,
                Path::new("/project"),
                Path::new("/project"),
                &[],
                &[],
                &denied,
            ),
            CommandDecision::Deny { .. },
        ));
        assert!(evaluate_command(
            r#"echo "$(id)""#,
            Path::new("/project"),
            Path::new("/project"),
            &[],
            &[],
            &denied,
        )
        .is_ask());

        // An MCP prompt carries no command and no scopes, so no command rule
        // is remembered for it: what it remembers is its tool.
        let mcp = crate::broker::PendingPrompt {
            kind: "command".into(),
            operation: crate::broker::PermissionOperation::McpTool,
            command: None,
            folder: None,
            suggested_rule: None,
            scope_options: Vec::new(),
            folders: Vec::new(),
            hosts: Vec::new(),
            mcp_tool: Some(McpToolGrant {
                server: "codegraph".into(),
                tool: "codegraph_explore".into(),
                source: "opencode.json".into(),
                fingerprint: "aaaa".into(),
            }),
            secret_folders: Vec::new(),
            url: None,
            session_id: "chat".into(),
            grant_session_id: "chat".into(),
        };
        for decision in ["deny_always", "allow_always", "allow_session"] {
            assert!(command_rules_for_decision(&mcp, decision, vec![]).is_empty());
        }
        let mut other_kind = pending;
        other_kind.kind = "web".into();
        assert!(command_rules_for_decision(&other_kind, "deny_always", vec![]).is_empty());
    }

    fn mcp_grant(tool: &str) -> McpToolGrant {
        McpToolGrant {
            server: "codegraph".into(),
            tool: tool.into(),
            source: "opencode.json".into(),
            fingerprint: "aaaa".into(),
        }
    }

    #[test]
    fn a_remembering_allow_keeps_the_mcp_tool_for_the_chat_or_in_the_settings() {
        use crate::permissions::McpGrantScope;

        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("pumr.sqlite")).unwrap();
        db.migrate().unwrap();
        let settings_path = dir.path().join("settings.json");
        let state = AppState::new(
            db,
            dir.path().to_path_buf(),
            settings_path.clone(),
            Settings::default(),
        );
        let grant = mcp_grant("codegraph_explore");
        let scope = |chat: &str| state.permissions.mcp_tool_grant_scope(chat, &grant);

        // A plain Yes and a No remember nothing.
        for decision in ["allow_once", "deny", "deny_always"] {
            assert!(!remember_mcp_tool(&state, "chat", &grant, decision).unwrap());
        }
        assert_eq!(scope("chat"), None);

        // In this chat: that chat only, and nothing is written to disk.
        assert!(remember_mcp_tool(&state, "chat", &grant, "allow_session").unwrap());
        assert_eq!(scope("chat"), Some(McpGrantScope::Chat));
        assert_eq!(scope("other"), None);
        assert!(state.settings().permissions.mcp_tool_grants.is_empty());
        assert!(!settings_path.exists());

        // Always: every chat, saved once and there again after a restart.
        for _ in 0..2 {
            assert!(remember_mcp_tool(&state, "chat", &grant, "allow_always").unwrap());
        }
        assert_eq!(scope("other"), Some(McpGrantScope::Always));
        let stored = config::load_settings(&settings_path);
        assert_eq!(stored.permissions.mcp_tool_grants, vec![grant.clone()]);
    }

    #[test]
    fn releasing_a_secret_folder_holds_for_the_chat_or_is_saved() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("pumr.sqlite")).unwrap();
        db.migrate().unwrap();
        let settings_path = dir.path().join("settings.json");
        let state = AppState::new(
            db,
            dir.path().to_path_buf(),
            settings_path.clone(),
            Settings::default(),
        );
        let folders = vec!["/home/me/secrets/credentials".to_string()];
        let released = |chat: &str| state.permissions.secret_folders_for(chat);

        // A plain Yes, a No, and a remembering Yes without a folder.
        for decision in ["allow_once", "deny", "deny_always"] {
            assert!(!release_secret_folders(&state, "chat", &folders, decision).unwrap());
        }
        assert!(!release_secret_folders(&state, "chat", &[], "allow_always").unwrap());
        assert!(released("chat").is_empty());

        assert!(release_secret_folders(&state, "chat", &folders, "allow_session").unwrap());
        assert_eq!(released("chat"), vec![PathBuf::from(&folders[0])]);
        assert!(released("other").is_empty());
        assert!(!settings_path.exists());

        for _ in 0..2 {
            assert!(release_secret_folders(&state, "chat", &folders, "allow_always").unwrap());
        }
        assert_eq!(released("other"), vec![PathBuf::from(&folders[0])]);
        assert_eq!(
            config::load_settings(&settings_path)
                .permissions
                .secret_folders,
            folders
        );
    }

    #[test]
    fn saving_the_settings_can_drop_a_remembered_approval_but_not_add_one() {
        let mut current = Settings::default();
        current.permissions.mcp_tool_grants =
            vec![mcp_grant("codegraph_explore"), mcp_grant("codegraph_node")];

        let mut saved = Settings::default();
        saved.permissions.mcp_tool_grants =
            vec![mcp_grant("codegraph_node"), mcp_grant("never_approved")];
        current.permissions.secret_folders = vec!["/home/me/secrets".into()];
        saved.permissions.secret_folders = vec!["/home/me/.ssh".into(), "/home/me/secrets".into()];
        current.permissions.path_folders = vec!["/opt/jdks/11/bin".into()];
        saved.permissions.path_folders = vec!["/opt/jdks/11/bin".into(), "/tmp/planted".into()];
        keep_granted(&mut saved, &current);
        assert_eq!(
            saved.permissions.mcp_tool_grants,
            vec![mcp_grant("codegraph_node")]
        );
        assert_eq!(saved.permissions.secret_folders, vec!["/home/me/secrets"]);
        assert_eq!(saved.permissions.path_folders, vec!["/opt/jdks/11/bin"]);
    }

    /// The scopes of a prompt about a folder on `PATH`: the folder, then the
    /// exact line, as `permissions` offers them.
    fn path_options(folder: &str, line: &str) -> Vec<CommandScopeOption> {
        vec![
            CommandScopeOption {
                kind: CommandScopeKind::PathFolder,
                rule: CommandRule::Exact(folder.into()),
            },
            CommandScopeOption {
                kind: CommandScopeKind::Exact,
                rule: CommandRule::Exact(line.into()),
            },
        ]
    }

    #[test]
    fn a_folder_chosen_for_path_is_trusted_instead_of_remembering_the_line() {
        let folder = "/home/me/.sdkman/candidates/java/11/bin";
        let line = "PATH=/home/me/.sdkman/candidates/java/11/bin:$PATH ./gradlew test";
        let options = path_options(folder, line);
        let chosen = vec![CommandRule::Exact(folder.into())];

        // The folder is what is remembered: no rule for the line next to it.
        assert_eq!(select_path_folders(&options, &chosen), vec![folder.to_string()]);
        assert!(select_command_rules(&options, chosen.clone()).is_empty());
        // The user picked the exact line instead: a rule, and no folder.
        let exact = vec![CommandRule::Exact(line.into())];
        assert!(select_path_folders(&options, &exact).is_empty());
        assert_eq!(select_command_rules(&options, exact.clone()), exact);
        // Nothing picked falls back to the exact line, as for every prompt.
        assert_eq!(select_command_rules(&options, Vec::new()), exact);
        // A folder the prompt did not offer is no choice at all.
        let other = vec![CommandRule::Exact("/tmp/planted".into())];
        assert!(select_path_folders(&options, &other).is_empty());
        assert_eq!(select_command_rules(&options, other), exact);

        // A second part of the line keeps its own rule next to the folder.
        let mut compound = options.clone();
        compound.push(CommandScopeOption {
            kind: CommandScopeKind::Exact,
            rule: CommandRule::Exact("eval \"$X\"".into()),
        });
        assert_eq!(
            select_command_rules(&compound, chosen.clone()),
            vec![CommandRule::Exact("eval \"$X\"".into())]
        );

        // Denying for good has no folder to trust: it remembers the line.
        let pending = crate::broker::PendingPrompt {
            kind: "command".into(),
            operation: crate::broker::PermissionOperation::Execute,
            command: Some(line.into()),
            folder: None,
            suggested_rule: Some("./gradlew *".into()),
            scope_options: options,
            folders: Vec::new(),
            hosts: Vec::new(),
            mcp_tool: None,
            secret_folders: Vec::new(),
            url: None,
            session_id: "chat".into(),
            grant_session_id: "chat".into(),
        };
        assert_eq!(
            command_rules_for_decision(&pending, "deny_always", chosen.clone()),
            exact
        );
        assert!(command_rules_for_decision(&pending, "allow_always", chosen).is_empty());
    }

    #[test]
    fn trusting_a_folder_on_path_holds_for_the_chat_or_is_saved() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("pumr.sqlite")).unwrap();
        db.migrate().unwrap();
        let settings_path = dir.path().join("settings.json");
        let state = AppState::new(
            db,
            dir.path().to_path_buf(),
            settings_path.clone(),
            Settings::default(),
        );
        let folders = vec!["/opt/jdks/11/bin".to_string()];
        let trusted = |chat: &str| state.permissions.path_folders_for(chat);

        for decision in ["allow_once", "deny", "deny_always"] {
            assert!(!trust_path_folders(&state, "chat", &folders, decision).unwrap());
        }
        assert!(!trust_path_folders(&state, "chat", &[], "allow_always").unwrap());
        assert!(trusted("chat").is_empty());

        assert!(trust_path_folders(&state, "chat", &folders, "allow_session").unwrap());
        assert_eq!(trusted("chat"), vec![PathBuf::from(&folders[0])]);
        assert!(trusted("other").is_empty());
        assert!(!settings_path.exists());

        for _ in 0..2 {
            assert!(trust_path_folders(&state, "chat", &folders, "allow_always").unwrap());
        }
        assert_eq!(trusted("other"), vec![PathBuf::from(&folders[0])]);
        assert_eq!(
            config::load_settings(&settings_path).permissions.path_folders,
            folders
        );
    }

    #[test]
    fn the_variables_of_a_project_are_stored_and_reach_its_commands() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("mercurius");
        std::fs::create_dir_all(&root).unwrap();
        let database = dir.path().join("pumr.sqlite");
        let open = || {
            let db = Db::open(&database).unwrap();
            db.migrate().unwrap();
            AppState::new(
                db,
                dir.path().to_path_buf(),
                dir.path().join("settings.json"),
                Settings::default(),
            )
        };
        let state = open();
        let project = state.db.upsert_project(&root.to_string_lossy()).unwrap();
        assert_eq!(project.environment, None);
        let set = |text: &str| apply_project_environment(&state, &project.id, text);
        let value = |state: &AppState, name: &str| {
            state
                .permissions
                .project_environment(&root)
                .into_iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value)
        };

        let text = "# JDK 11\nJAVA_HOME=/opt/jdks/11\nPATH=$JAVA_HOME/bin:$PATH";
        let saved = set(&format!("\n{text}\n  ")).unwrap();
        assert_eq!(saved.environment.as_deref(), Some(text));
        assert_eq!(value(&state, "JAVA_HOME").as_deref(), Some("/opt/jdks/11"));
        assert!(value(&state, "PATH").unwrap().starts_with("/opt/jdks/11/bin:"));

        // Text that cannot be read changes nothing and says which line.
        let error = set("JAVA_HOME=/opt/jdks/25\nsdk use java 25").unwrap_err();
        assert!(error.to_string().contains("line 2"), "{error}");
        assert_eq!(value(&state, "JAVA_HOME").as_deref(), Some("/opt/jdks/11"));
        assert_eq!(
            state.db.get_project(&project.id).unwrap().environment.as_deref(),
            Some(text)
        );

        // They are there again after a restart.
        let restarted = open();
        assert_eq!(value(&restarted, "JAVA_HOME").as_deref(), Some("/opt/jdks/11"));

        // An empty text takes them away.
        assert_eq!(set("  \n").unwrap().environment, None);
        assert!(state.permissions.project_environment(&root).is_empty());
    }

    #[test]
    fn a_debug_log_is_told_what_was_granted_without_being_saved() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("mercurius");
        std::fs::create_dir_all(&root).unwrap();
        let db = Db::open(&dir.path().join("pumr.sqlite")).unwrap();
        db.migrate().unwrap();
        let state = AppState::new(
            db,
            dir.path().to_path_buf(),
            dir.path().join("settings.json"),
            Settings::default(),
        );
        let project = state.db.upsert_project(&root.to_string_lossy()).unwrap();
        apply_project_environment(
            &state,
            &project.id,
            "API_TOKEN=secret-value\nPATH=/opt/jdks/11/bin:/usr/bin",
        )
        .unwrap();
        state.permissions.add_session_folder("/work/shared");
        state.permissions.add_session_read_folder("/opt/jdks");
        state.permissions.add_session_path_folder("chat", "/opt/jdks/11/bin");
        state.permissions.add_session_secret_folder("chat", "/home/me/secrets");
        let rule = CommandRule::Glob("./gradlew *".into());
        state.permissions.add_session_command_rule("chat", &rule);

        let told = permission_state(&state, "chat", Some(&project.id));
        assert_eq!(told.command_path.as_deref(), Some("/opt/jdks/11/bin:/usr/bin"));
        // The names of the project's variables, never a value.
        assert_eq!(told.project_variables, vec!["API_TOKEN", "PATH"]);
        assert!(!serde_json::to_string(&told).unwrap().contains("secret-value"));
        assert_eq!(told.session_folders, vec!["/work/shared"]);
        assert_eq!(told.session_read_folders, vec!["/opt/jdks"]);
        assert_eq!(told.chat_path_folders, vec!["/opt/jdks/11/bin"]);
        assert_eq!(told.chat_secret_folders, vec!["/home/me/secrets"]);
        assert_eq!(told.chat_command_rules, vec![rule]);

        // Another chat has the session's folders and nothing of that chat's.
        let other = permission_state(&state, "other", None);
        assert_eq!(other.session_read_folders, vec!["/opt/jdks"]);
        assert!(other.chat_path_folders.is_empty() && other.chat_command_rules.is_empty());
        assert!(other.project_variables.is_empty());
        assert_ne!(other.command_path, told.command_path);
    }

    #[test]
    fn a_folder_is_remembered_for_reading_or_for_changes() {
        let mut permissions = config::PermissionSettings::default();
        // Asked about reading: opened for reading, once.
        assert!(remember_folder(&mut permissions, "/opt/jdks", true));
        assert!(!remember_folder(&mut permissions, "/opt/jdks", true));
        assert_eq!(permissions.read_folders, vec!["/opt/jdks"]);
        assert!(permissions.extra_folders.is_empty());
        // Asked about a change later: it moves to the folders for changes.
        assert!(remember_folder(&mut permissions, "/opt/jdks", false));
        assert_eq!(permissions.extra_folders, vec!["/opt/jdks"]);
        assert!(permissions.read_folders.is_empty());
        // What may be changed may be read: nothing to add, either way.
        assert!(!remember_folder(&mut permissions, "/opt/jdks", true));
        assert!(!remember_folder(&mut permissions, "/opt/jdks", false));
        assert!(permissions.read_folders.is_empty());
        assert_eq!(permissions.extra_folders, vec!["/opt/jdks"]);
    }
}

/// Stores what a remembering allow on an MCP tool prompt grants: the tool for
/// this chat and its subagents, or for every chat in the settings. Returns
/// whether the decision remembers anything.
fn remember_mcp_tool(
    state: &AppState,
    conversation_id: &str,
    grant: &McpToolGrant,
    decision: &str,
) -> Result<bool> {
    match decision {
        "allow_session" => {
            state
                .permissions
                .add_session_mcp_tool_grant(conversation_id, grant);
            Ok(true)
        }
        "allow_always" => {
            let mut settings = state.settings();
            if !settings.permissions.mcp_tool_grants.contains(grant) {
                settings.permissions.mcp_tool_grants.push(grant.clone());
                config::save_settings(&state.settings_path, &settings)?;
                state.set_settings(settings);
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Stores which folders' sensitive files commands may use from now on: for
/// this chat and its subagents, or for every chat in the settings. Returns
/// whether the decision released anything.
fn release_secret_folders(
    state: &AppState,
    conversation_id: &str,
    folders: &[String],
    decision: &str,
) -> Result<bool> {
    if folders.is_empty() {
        return Ok(false);
    }
    match decision {
        "allow_session" => {
            for folder in folders {
                state
                    .permissions
                    .add_session_secret_folder(conversation_id, folder);
            }
            Ok(true)
        }
        "allow_always" => {
            let mut settings = state.settings();
            let before = settings.permissions.secret_folders.len();
            for folder in folders {
                if !settings.permissions.secret_folders.contains(folder) {
                    settings.permissions.secret_folders.push(folder.clone());
                }
            }
            if settings.permissions.secret_folders.len() != before {
                config::save_settings(&state.settings_path, &settings)?;
                state.set_settings(settings);
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Stores which folders commands may put on `PATH` from now on: for this
/// chat and its subagents, or for every chat in the settings. Returns
/// whether the decision trusted anything.
fn trust_path_folders(
    state: &AppState,
    conversation_id: &str,
    folders: &[String],
    decision: &str,
) -> Result<bool> {
    if folders.is_empty() {
        return Ok(false);
    }
    match decision {
        "allow_session" => {
            for folder in folders {
                state
                    .permissions
                    .add_session_path_folder(conversation_id, folder);
            }
            Ok(true)
        }
        "allow_always" => {
            let mut settings = state.settings();
            let before = settings.permissions.path_folders.len();
            for folder in folders {
                if !settings.permissions.path_folders.contains(folder) {
                    settings.permissions.path_folders.push(folder.clone());
                }
            }
            if settings.permissions.path_folders.len() != before {
                config::save_settings(&state.settings_path, &settings)?;
                state.set_settings(settings);
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Adds `folder` to the folders the assistant may use without asking: to
/// the ones it may only read when `read_only`, else to the ones it may
/// change. A folder it may change needs no entry for reading. Returns
/// whether a list changed.
fn remember_folder(
    permissions: &mut config::PermissionSettings,
    folder: &str,
    read_only: bool,
) -> bool {
    let writable = permissions.extra_folders.iter().any(|entry| entry == folder);
    if read_only {
        if writable || permissions.read_folders.iter().any(|entry| entry == folder) {
            return false;
        }
        permissions.read_folders.push(folder.to_string());
        return true;
    }
    let before = permissions.read_folders.len();
    permissions.read_folders.retain(|entry| entry != folder);
    if !writable {
        permissions.extra_folders.push(folder.to_string());
    }
    !writable || permissions.read_folders.len() != before
}

#[tauri::command]
pub fn resolve_permission(
    state: State<'_, AppState>,
    request_id: String,
    decision: String,
    rules: Option<Vec<String>>,
    command_rules: Option<Vec<CommandRule>>,
    folder: Option<String>,
    folders: Option<Vec<String>>,
    prompt_kind: Option<String>,
    hosts: Option<Vec<String>>,
    secret_folders: Option<Vec<String>>,
) -> Result<()> {
    // Never act on a decision that does not match a prompt the backend is
    // actually waiting on. This stops a renderer from persisting an allow rule
    // or extra folder without a real, user-visible prompt.
    let Some(pending) = state.broker.pending_prompt(&request_id) else {
        return Ok(());
    };
    // The renderer's `folder`/`folders` are intentionally ignored as grants: the
    // backend persists only the folders it proposed, so a renderer cannot widen
    // access. `folders` is intersected with what the prompt offered below.
    let _ = (prompt_kind, folder);
    let allowed = decision != "deny" && decision != "deny_always";
    let is_web = pending.kind.starts_with("web");
    let is_command = pending.kind == "command";
    let submitted_rules = command_rules.unwrap_or_default();
    // What a remembering choice remembers.
    let remembers = matches!(decision.as_str(), "allow_session" | "allow_always");
    // Folders the prompt offered to trust on `PATH`, chosen like a rule.
    let chosen_path_folders = if is_command && remembers {
        select_path_folders(&pending.scope_options, &submitted_rules)
    } else {
        Vec::new()
    };
    let chosen_rules = command_rules_for_decision(&pending, &decision, submitted_rules);
    // A prompt about reading opens its folders for reading only.
    let read_only = pending.operation.reads_only();
    // Only folders this prompt actually offered can be whitelisted. Deduplicate
    // while preserving the backend order.
    let mut chosen_folders: Vec<String> = Vec::new();
    for candidate in folders.unwrap_or_default() {
        let candidate = candidate.trim().to_string();
        if candidate.is_empty() {
            continue;
        }
        if pending.folders.iter().any(|folder| folder == &candidate)
            && !chosen_folders.contains(&candidate)
        {
            chosen_folders.push(candidate);
        }
    }
    // Websites a command prompt offered, intersected like folders.
    let mut chosen_hosts: Vec<String> = Vec::new();
    for candidate in hosts.unwrap_or_default() {
        let candidate = candidate.trim().to_lowercase();
        if pending.hosts.iter().any(|host| host == &candidate) && !chosen_hosts.contains(&candidate)
        {
            chosen_hosts.push(candidate);
        }
    }
    // Folders whose sensitive files the prompt offered to release,
    // intersected like folders.
    let mut chosen_secret_folders: Vec<String> = Vec::new();
    for candidate in secret_folders.unwrap_or_default() {
        if pending.secret_folders.contains(&candidate)
            && !chosen_secret_folders.contains(&candidate)
        {
            chosen_secret_folders.push(candidate);
        }
    }
    // A website prompt saves the rule the user edited only while it still
    // covers the requested host (and, to allow, stays narrow); otherwise the
    // backend's proposed host. Command decision metadata is display-only.
    let rule = if is_command {
        chosen_rules
            .first()
            .map(|rule| rule.value().to_string())
            .or_else(|| chosen_path_folders.first().cloned())
    } else {
        let requested_host = pending
            .url
            .as_deref()
            .and_then(|url| reqwest::Url::parse(url).ok())
            .and_then(|url| url.host_str().map(str::to_string));
        let edited = rules
            .unwrap_or_default()
            .into_iter()
            .next()
            .map(|rule| rule.trim().to_lowercase())
            .filter(|rule| {
                is_web
                    && requested_host.as_deref().is_some_and(|host| {
                        crate::permissions::website_rule_fits(rule, host, allowed)
                    })
            });
        edited.or_else(|| {
            pending
                .suggested_rule
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        })
    };
    let folder = pending
        .folder
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    // An MCP tool prompt remembers the tool rather than a command rule; the
    // permission log names it the same way.
    let rule = rule.or_else(|| {
        pending
            .mcp_tool
            .as_ref()
            .filter(|_| remembers)
            .map(|grant| format!("{} ({})", grant.tool, grant.server))
    });
    // Whether this decision granted anything reusable (a rule, folder,
    // website or MCP tool). Queued prompts the grant covers are then
    // auto-resolved, like opencode's "always" reply approving every pending
    // request it matches.
    let mut grants_applied = false;
    if is_web {
        let mut settings = state.settings();
        let mut changed = false;
        if allowed && decision == "allow_always" {
            if let Some(rule) = &rule {
                if !settings
                    .permissions
                    .allowed_websites
                    .iter()
                    .any(|entry| entry == rule)
                {
                    settings.permissions.allowed_websites.push(rule.clone());
                    changed = true;
                }
            }
        }
        if !allowed && decision == "deny_always" {
            if let Some(rule) = &rule {
                if !settings
                    .permissions
                    .denied_websites
                    .iter()
                    .any(|entry| entry == rule)
                {
                    settings.permissions.denied_websites.push(rule.clone());
                    changed = true;
                }
            }
        }
        if allowed && decision == "allow_session" {
            if let Some(rule) = &rule {
                state.permissions.add_session_website(rule);
                grants_applied = true;
            }
        }
        if changed {
            grants_applied = true;
            config::save_settings(&state.settings_path, &settings)?;
            state.set_settings(settings);
        }
    } else if allowed && decision == "allow_always" {
        let mut settings = state.settings();
        let mut changed = false;
        if is_command {
            for rule in &chosen_rules {
                if !settings
                    .permissions
                    .command_rules
                    .iter()
                    .any(|entry| entry == rule)
                {
                    settings.permissions.command_rules.push(rule.clone());
                    changed = true;
                }
            }
        }
        for folder in folder.iter().chain(&chosen_folders) {
            changed |= remember_folder(&mut settings.permissions, folder, read_only);
        }
        for host in &chosen_hosts {
            if !settings
                .permissions
                .allowed_websites
                .iter()
                .any(|entry| entry == host)
            {
                settings.permissions.allowed_websites.push(host.clone());
                changed = true;
            }
        }
        if changed {
            grants_applied = true;
            config::save_settings(&state.settings_path, &settings)?;
            state.set_settings(settings);
        }
    } else if allowed && decision == "allow_session" {
        // A command granted "in this chat" is remembered for the whole
        // conversation (root session, shared with subagents) while a folder or
        // website granted for the session stays available until the app
        // restarts. None of these are written to settings.
        if is_command {
            for rule in &chosen_rules {
                state
                    .permissions
                    .add_session_command_rule(&pending.grant_session_id, rule);
                grants_applied = true;
            }
        }
        for folder in folder.iter().chain(&chosen_folders) {
            if read_only {
                state.permissions.add_session_read_folder(folder);
            } else {
                state.permissions.add_session_folder(folder);
            }
            grants_applied = true;
        }
        for host in &chosen_hosts {
            state.permissions.add_session_website(host);
            grants_applied = true;
        }
    } else if !allowed && decision == "deny_always" && is_command {
        // Persist chosen scopes or the backend-owned exact fallback for an
        // unscoped shell command. MCP prompts have no remembered fallback.
        let mut settings = state.settings();
        let mut changed = false;
        for rule in &chosen_rules {
            if !settings
                .permissions
                .denied_command_rules
                .iter()
                .any(|entry| entry == rule)
            {
                settings.permissions.denied_command_rules.push(rule.clone());
                changed = true;
            }
        }
        if changed {
            config::save_settings(&state.settings_path, &settings)?;
            state.set_settings(settings);
        }
    }
    if allowed {
        if let Some(grant) = &pending.mcp_tool {
            grants_applied |=
                remember_mcp_tool(&state, &pending.grant_session_id, grant, &decision)?;
        }
        grants_applied |= release_secret_folders(
            &state,
            &pending.grant_session_id,
            &chosen_secret_folders,
            &decision,
        )?;
        grants_applied |= trust_path_folders(
            &state,
            &pending.grant_session_id,
            &chosen_path_folders,
            &decision,
        )?;
    }
    state.broker.resolve(
        &request_id,
        PermissionDecision {
            allowed,
            rule,
            folder,
            decided_by: "user".to_string(),
            decision: Some(decision.clone()),
        },
    );
    if !allowed {
        // opencode's reject cascade: one denial stops the chat's whole pending
        // batch instead of making the user deny each queued prompt.
        state
            .broker
            .deny_chat(&pending.grant_session_id, &request_id);
    } else if grants_applied {
        // A fresh grant (rule, folder or website) covers other queued prompts
        // of this chat; resolve them without asking again.
        state
            .broker
            .auto_resolve(&pending.grant_session_id, &state.permissions);
    }
    Ok(())
}

/// The newest permission decisions of one chat (or of all chats), newest first.
#[tauri::command]
pub fn list_permission_audit(
    state: State<'_, AppState>,
    conversation_id: Option<String>,
    limit: Option<usize>,
) -> Result<Vec<crate::models::PermissionAuditEntry>> {
    state
        .db
        .list_permission_audit(conversation_id.as_deref(), limit.unwrap_or(500).min(5_000))
}

/// Deletes the permission history of one chat, or all of it.
#[tauri::command]
pub fn clear_permission_audit(
    state: State<'_, AppState>,
    conversation_id: Option<String>,
) -> Result<()> {
    state.db.clear_permission_audit(conversation_id.as_deref())
}

#[tauri::command]
pub fn resolve_question(
    state: State<'_, AppState>,
    request_id: String,
    answers: Option<Vec<QuestionAnswer>>,
) -> Result<()> {
    state.questions.resolve(&request_id, answers);
    Ok(())
}

/// Answers a `ModelChoiceRequest` with the picked model id; `None` skips it.
#[tauri::command]
pub fn resolve_model_choice(
    state: State<'_, AppState>,
    request_id: String,
    model: Option<String>,
) -> Result<()> {
    state.model_choices.resolve(&request_id, model);
    Ok(())
}

/// Answers the card of a suggestion for pumr's memory (see `crate::memory`):
/// "save" keeps its text as the user left it, "decline" keeps nothing and
/// "disable" also switches the agent's own suggestions off.
#[tauri::command]
pub fn resolve_memory_suggestion(
    state: State<'_, AppState>,
    session_id: String,
    id: i64,
    decision: String,
    text: Option<String>,
) -> Result<Settings> {
    answer_memory_suggestion(&state, &session_id, id, &decision, text.as_deref())
}

fn answer_memory_suggestion(
    state: &AppState,
    session_id: &str,
    id: i64,
    decision: &str,
    text: Option<&str>,
) -> Result<Settings> {
    let decision = crate::memory::Decision::parse(decision)
        .ok_or_else(|| AppError::msg("Unknown answer to a memory suggestion."))?;
    let mut settings = state.settings();
    let open = state.db.session_memory_suggestions(session_id)?;
    // A card that is gone was answered already: a second click saves nothing.
    let Some(suggestion) = open.iter().find(|suggestion| suggestion.id == id) else {
        return Ok(settings);
    };
    crate::memory::apply(&mut settings.memory, suggestion, decision, text)
        .map_err(AppError::msg)?;
    // The settings first: were the card taken off before its entry is
    // stored, a failure in between would lose what the user said yes to.
    config::save_settings(&state.settings_path, &settings)?;
    state.set_settings(settings.clone());
    state
        .db
        .settle_memory_suggestion(session_id, id, decision.outcome())?;
    Ok(settings)
}

#[tauri::command]
pub fn add_website_rule(state: State<'_, AppState>, rule: String, allow: bool) -> Result<Settings> {
    let mut settings = state.settings();
    let rule = rule.trim().to_string();
    if !rule.is_empty() {
        let exists = if allow {
            settings
                .permissions
                .allowed_websites
                .iter()
                .any(|entry| entry == &rule)
        } else {
            settings
                .permissions
                .denied_websites
                .iter()
                .any(|entry| entry == &rule)
        };
        if !exists {
            if allow {
                settings.permissions.allowed_websites.push(rule);
            } else {
                settings.permissions.denied_websites.push(rule);
            }
            config::save_settings(&state.settings_path, &settings)?;
            state.set_settings(settings.clone());
        }
    }
    Ok(settings)
}

#[tauri::command]
pub fn delete_website_rule(
    state: State<'_, AppState>,
    rule: String,
    allow: bool,
) -> Result<Settings> {
    let mut settings = state.settings();
    if allow {
        settings
            .permissions
            .allowed_websites
            .retain(|entry| entry != &rule);
    } else {
        settings
            .permissions
            .denied_websites
            .retain(|entry| entry != &rule);
    }
    config::save_settings(&state.settings_path, &settings)?;
    state.set_settings(settings.clone());
    Ok(settings)
}

#[tauri::command]
pub fn add_command_rule(
    state: State<'_, AppState>,
    rule: CommandRule,
    allow: bool,
) -> Result<Settings> {
    let mut settings = state.settings();
    let rule = rule.trimmed();
    if !rule.value().is_empty() {
        let list = if allow {
            &mut settings.permissions.command_rules
        } else {
            &mut settings.permissions.denied_command_rules
        };
        if !list.iter().any(|entry| entry == &rule) {
            list.push(rule);
            config::save_settings(&state.settings_path, &settings)?;
            state.set_settings(settings.clone());
        }
    }
    Ok(settings)
}

#[tauri::command]
pub fn delete_command_rule(
    state: State<'_, AppState>,
    rule: CommandRule,
    allow: bool,
) -> Result<Settings> {
    let mut settings = state.settings();
    if allow {
        settings
            .permissions
            .command_rules
            .retain(|entry| entry != &rule);
    } else {
        settings
            .permissions
            .denied_command_rules
            .retain(|entry| entry != &rule);
    }
    config::save_settings(&state.settings_path, &settings)?;
    state.set_settings(settings.clone());
    Ok(settings)
}

/// Takes back the release of a folder's sensitive files: commands that use
/// one ask again.
#[tauri::command]
pub fn delete_secret_folder(state: State<'_, AppState>, folder: String) -> Result<Settings> {
    let mut settings = state.settings();
    settings
        .permissions
        .secret_folders
        .retain(|entry| entry != &folder);
    config::save_settings(&state.settings_path, &settings)?;
    state.set_settings(settings.clone());
    Ok(settings)
}

/// Stops trusting a folder on `PATH`: a command that puts it there asks
/// again.
#[tauri::command]
pub fn delete_path_folder(state: State<'_, AppState>, folder: String) -> Result<Settings> {
    let mut settings = state.settings();
    settings
        .permissions
        .path_folders
        .retain(|entry| entry != &folder);
    config::save_settings(&state.settings_path, &settings)?;
    state.set_settings(settings.clone());
    Ok(settings)
}

/// Stops always allowing an MCP tool: its next call asks again.
#[tauri::command]
pub fn delete_mcp_tool_grant(state: State<'_, AppState>, grant: McpToolGrant) -> Result<Settings> {
    let mut settings = state.settings();
    settings
        .permissions
        .mcp_tool_grants
        .retain(|entry| entry != &grant);
    config::save_settings(&state.settings_path, &settings)?;
    state.set_settings(settings.clone());
    Ok(settings)
}

#[tauri::command]
pub fn get_file_ignore_catalog() -> Vec<crate::permissions::IgnoreCatalogEntry> {
    crate::permissions::ignore_catalog()
}

#[tauri::command]
pub fn list_processes(state: State<'_, AppState>) -> Vec<ProcessInfo> {
    state.processes.list()
}

#[tauri::command]
pub fn stop_process(state: State<'_, AppState>, process_id: String) -> Result<()> {
    state.processes.stop(&process_id)
}

/// Opens a terminal in the project's folder, streaming its output to
/// `channel`, and returns its id.
#[tauri::command]
pub fn terminal_open(
    state: State<'_, AppState>,
    project_id: String,
    cols: u16,
    rows: u16,
    channel: Channel<TerminalEvent>,
) -> Result<String> {
    let root = project_root(&state, &project_id)?;
    state.terminals.open(
        &root,
        cols,
        rows,
        Arc::new(move |event| {
            let _ = channel.send(event);
        }),
    )
}

// The terminal commands below are synchronous so they run on the main thread
// in the order the webview sent them, which keeps keystrokes in order.

#[tauri::command]
pub fn terminal_write(state: State<'_, AppState>, terminal_id: String, data: String) -> Result<()> {
    state.terminals.write(&terminal_id, &data)
}

#[tauri::command]
pub fn terminal_resize(
    state: State<'_, AppState>,
    terminal_id: String,
    cols: u16,
    rows: u16,
) -> Result<()> {
    state.terminals.resize(&terminal_id, cols, rows)
}

/// Whether a program runs in the terminal, so that a command sent to it would
/// not reach the shell.
#[tauri::command]
pub fn terminal_busy(state: State<'_, AppState>, terminal_id: String) -> Result<bool> {
    state.terminals.busy(&terminal_id)
}

#[tauri::command]
pub fn terminal_close(state: State<'_, AppState>, terminal_id: String) {
    state.terminals.close(&terminal_id);
}

/// Closes every terminal, e.g. those a reloaded page can no longer reach.
#[tauri::command]
pub fn terminal_close_all(state: State<'_, AppState>) {
    state.terminals.close_all();
}

#[tauri::command]
pub async fn get_git_info(state: State<'_, AppState>, project_id: String) -> Result<GitInfo> {
    in_project(&state, &project_id, |root| Ok(git::project_git_info(root))).await
}

fn project_root(state: &AppState, project_id: &str) -> Result<PathBuf> {
    let project = state.db.get_project(project_id)?;
    Ok(PathBuf::from(project.path))
}

/// Runs blocking work (git processes, hooks, network, large work trees) on a
/// worker thread. Tauri runs synchronous commands on the main thread, where
/// they would freeze the window until they return.
async fn blocking<T, F>(operation: F) -> Result<T>
where
    F: FnOnce() -> Result<T> + Send + 'static,
    T: Send + 'static,
{
    tauri::async_runtime::spawn_blocking(operation)
        .await
        .map_err(|error| AppError::msg(error.to_string()))?
}

/// Runs a git operation on a project's work tree off the main thread.
async fn in_project<T, F>(state: &AppState, project_id: &str, operation: F) -> Result<T>
where
    F: FnOnce(&Path) -> Result<T> + Send + 'static,
    T: Send + 'static,
{
    let root = project_root(state, project_id)?;
    blocking(move || operation(&root)).await
}

#[tauri::command]
pub async fn get_git_status(state: State<'_, AppState>, project_id: String) -> Result<GitStatus> {
    in_project(&state, &project_id, git::project_git_status).await
}

#[tauri::command]
pub async fn get_git_refs(state: State<'_, AppState>, project_id: String) -> Result<GitRefs> {
    in_project(&state, &project_id, git::project_git_refs).await
}

#[tauri::command]
pub async fn get_git_commits(
    state: State<'_, AppState>,
    project_id: String,
    query: Option<String>,
    path: Option<String>,
    skip: Option<usize>,
    limit: Option<usize>,
) -> Result<Vec<GitCommit>> {
    in_project(&state, &project_id, move |root| {
        git::project_commits(
            root,
            query.as_deref(),
            path.as_deref(),
            skip.unwrap_or(0),
            limit.unwrap_or(50),
        )
    })
    .await
}

#[tauri::command]
pub async fn get_git_commit(
    state: State<'_, AppState>,
    project_id: String,
    hash: String,
) -> Result<GitCommitDetail> {
    in_project(&state, &project_id, move |root| {
        git::project_commit_detail(root, &hash)
    })
    .await
}

#[tauri::command]
pub async fn get_git_commit_file_diff(
    state: State<'_, AppState>,
    project_id: String,
    hash: String,
    path: String,
) -> Result<FileDiff> {
    in_project(&state, &project_id, move |root| {
        git::project_commit_file_diff(root, &hash, &path)
    })
    .await
}

#[tauri::command]
pub async fn get_git_file_diff(
    state: State<'_, AppState>,
    project_id: String,
    path: String,
    staged: bool,
) -> Result<FileDiff> {
    in_project(&state, &project_id, move |root| {
        git::project_file_diff(root, &path, staged)
    })
    .await
}

/// The diff of one changed path split into hunks, for line staging.
#[tauri::command]
pub async fn get_git_file_hunks(
    state: State<'_, AppState>,
    project_id: String,
    path: String,
    staged: bool,
    context: u32,
    ignore_whitespace: bool,
) -> Result<GitHunkDiff> {
    in_project(&state, &project_id, move |root| {
        git::project_file_hunks(root, &path, staged, context, ignore_whitespace)
    })
    .await
}

/// Stages, unstages or discards single lines of a hunk diff.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn git_apply_lines(
    state: State<'_, AppState>,
    project_id: String,
    path: String,
    staged: bool,
    action: String,
    context: u32,
    fingerprint: String,
    lines: Vec<u32>,
) -> Result<()> {
    in_project(&state, &project_id, move |root| {
        git::git_apply_lines(root, &path, staged, &action, context, &fingerprint, &lines)
    })
    .await
}

#[tauri::command]
pub async fn git_stage(
    state: State<'_, AppState>,
    project_id: String,
    path: Option<String>,
) -> Result<()> {
    in_project(&state, &project_id, move |root| {
        git::git_stage(root, path.as_deref())
    })
    .await
}

#[tauri::command]
pub async fn git_unstage(
    state: State<'_, AppState>,
    project_id: String,
    path: Option<String>,
) -> Result<()> {
    in_project(&state, &project_id, move |root| {
        git::git_unstage(root, path.as_deref())
    })
    .await
}

#[tauri::command]
pub async fn git_stage_paths(
    state: State<'_, AppState>,
    project_id: String,
    paths: Vec<String>,
) -> Result<()> {
    in_project(&state, &project_id, move |root| {
        git::git_stage_paths(root, &paths)
    })
    .await
}

#[tauri::command]
pub async fn git_unstage_paths(
    state: State<'_, AppState>,
    project_id: String,
    paths: Vec<String>,
) -> Result<()> {
    in_project(&state, &project_id, move |root| {
        git::git_unstage_paths(root, &paths)
    })
    .await
}

/// Discards unstaged changes; the one command for single files and selections,
/// so both behave the same.
#[tauri::command]
pub async fn git_discard_paths(
    state: State<'_, AppState>,
    project_id: String,
    paths: Vec<String>,
) -> Result<()> {
    in_project(&state, &project_id, move |root| {
        git::git_discard_paths(root, &paths)
    })
    .await
}

#[tauri::command]
pub async fn get_git_blame(
    state: State<'_, AppState>,
    project_id: String,
    path: String,
) -> Result<Vec<GitBlameLine>> {
    in_project(&state, &project_id, move |root| {
        git::project_blame(root, &path)
    })
    .await
}

#[tauri::command]
pub async fn git_ignore(
    state: State<'_, AppState>,
    project_id: String,
    path: String,
) -> Result<()> {
    in_project(&state, &project_id, move |root| {
        git::git_ignore(root, &path)
    })
    .await
}

/// Resolves a conflicted path with `ours` or `theirs`.
#[tauri::command]
pub async fn git_resolve_conflict(
    state: State<'_, AppState>,
    project_id: String,
    path: String,
    side: String,
) -> Result<()> {
    in_project(&state, &project_id, move |root| {
        git::git_resolve_conflict(root, &path, &side)
    })
    .await
}

#[tauri::command]
pub async fn git_cherry_pick(
    state: State<'_, AppState>,
    project_id: String,
    hash: String,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_cherry_pick(root, &hash)
    })
    .await
}

#[tauri::command]
pub async fn git_revert(
    state: State<'_, AppState>,
    project_id: String,
    hash: String,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_revert(root, &hash)
    })
    .await
}

#[tauri::command]
pub async fn git_reset(
    state: State<'_, AppState>,
    project_id: String,
    hash: String,
    mode: String,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_reset(root, &hash, &mode)
    })
    .await
}

#[tauri::command]
pub async fn git_checkout_commit(
    state: State<'_, AppState>,
    project_id: String,
    hash: String,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_checkout_commit(root, &hash)
    })
    .await
}

/// Staged diff text sent to the model; enough to describe most commits
/// without paying for a huge prompt.
const COMMIT_MESSAGE_MAX_PATCH_CHARS: usize = 40_000;

const COMMIT_MESSAGE_SYSTEM_PROMPT: &str = "You write git commit messages for staged changes. Reply with the commit message only, without quotes, code fences or commentary. Start with a subject line of at most 72 characters in the imperative mood that says what the change does. If the change needs explaining, add a blank line and a short body that says what changed and why, wrapped at 72 characters; leave the body out for small, obvious changes. Follow the style of the recent commit subjects you are given, including any prefix convention such as \"feat:\" or a ticket number, and write in their language.";

/// Drafts a commit message for the staged changes with the configured model.
#[tauri::command]
pub async fn git_generate_commit_message(
    state: State<'_, AppState>,
    project_id: String,
) -> Result<String> {
    let settings = state.settings();
    let model = settings
        .model
        .commit_message_model
        .clone()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| settings.model.default_model.clone())
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| AppError::msg("No model configured. Pick a default model in Settings."))?;
    state.load_catalog().await;
    let client = state.llm();
    client.keys.require(&model)?;
    let summary = in_project(&state, &project_id, |root| {
        git::staged_summary(root, COMMIT_MESSAGE_MAX_PATCH_CHARS)
    })
    .await?;

    let mut prompt = String::new();
    if let Some(branch) = &summary.branch {
        prompt.push_str(&format!("Branch: {branch}\n\n"));
    }
    if !summary.recent_subjects.is_empty() {
        prompt.push_str("Recent commit subjects:\n");
        for subject in &summary.recent_subjects {
            prompt.push_str(&format!("- {subject}\n"));
        }
        prompt.push('\n');
    }
    prompt.push_str(&format!("Staged files:\n{}\n\nStaged diff", summary.stat));
    if summary.truncated {
        prompt.push_str(" (cut off; the file list above is complete)");
    }
    prompt.push_str(&format!(":\n{}", summary.patch));

    let fallback_pricing = state
        .cached_models()
        .and_then(|models| models.into_iter().find(|entry| entry.id == model))
        .map(|entry| {
            (
                entry.prompt_price_per_m / 1_000_000.0,
                entry.completion_price_per_m / 1_000_000.0,
            )
        });
    let registration = state.register_cancel(&format!("commit-message:{project_id}"));
    let mut reply = String::new();
    let result = client
        .stream_chat(
            &model,
            vec![
                ChatMessage::text("system", COMMIT_MESSAGE_SYSTEM_PROMPT),
                ChatMessage::text("user", prompt),
            ],
            None,
            None,
            fallback_pricing,
            &[],
            PromptCache::off(),
            registration.token(),
            &mut |chunk| {
                if let ChatChunk::Delta(text) = chunk {
                    reply.push_str(&text);
                }
            },
        )
        .await;
    drop(registration);
    result?;

    let message = clean_commit_message(&reply);
    if message.is_empty() {
        return Err(AppError::msg("The model returned an empty commit message."));
    }
    Ok(message)
}

/// Strips what models tend to wrap a commit message in: code fences,
/// surrounding quotes and blank lines.
fn clean_commit_message(reply: &str) -> String {
    let lines: Vec<&str> = reply
        .trim()
        .lines()
        .filter(|line| !line.trim_start().starts_with("```"))
        .collect();
    let text = lines.join("\n");
    let text = text.trim();
    let text = text
        .strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
        .unwrap_or(text);
    text.trim().to_string()
}

#[tauri::command]
pub async fn reveal_path(
    state: State<'_, AppState>,
    project_id: String,
    path: String,
) -> Result<()> {
    in_project(&state, &project_id, move |root| {
        git::reveal_path(root, &path)
    })
    .await
}

#[tauri::command]
pub async fn git_commit(
    state: State<'_, AppState>,
    project_id: String,
    message: String,
    amend: bool,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_commit(root, &message, amend)
    })
    .await
}

#[tauri::command]
pub async fn git_checkout(
    state: State<'_, AppState>,
    project_id: String,
    branch: String,
    track: Option<bool>,
    local_branch: Option<String>,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_checkout(
            root,
            &branch,
            track.unwrap_or(false),
            local_branch.as_deref(),
        )
    })
    .await
}

#[tauri::command]
pub async fn git_fetch(state: State<'_, AppState>, project_id: String) -> Result<String> {
    in_project(&state, &project_id, git::git_fetch).await
}

#[tauri::command]
pub async fn git_pull(
    state: State<'_, AppState>,
    project_id: String,
    strategy: Option<String>,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_pull(root, strategy.as_deref())
    })
    .await
}

#[tauri::command]
pub async fn git_push(state: State<'_, AppState>, project_id: String) -> Result<String> {
    in_project(&state, &project_id, git::git_push).await
}

#[tauri::command]
pub async fn git_fast_forward(
    state: State<'_, AppState>,
    project_id: String,
    branch: String,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_fast_forward(root, &branch)
    })
    .await
}

#[tauri::command]
pub async fn git_merge(
    state: State<'_, AppState>,
    project_id: String,
    branch: String,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_merge(root, &branch)
    })
    .await
}

#[tauri::command]
pub async fn git_rebase(
    state: State<'_, AppState>,
    project_id: String,
    onto: String,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_rebase(root, &onto)
    })
    .await
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RebaseTodoEntry {
    pub action: String,
    pub hash: String,
}

#[tauri::command]
pub async fn git_rebase_interactive(
    state: State<'_, AppState>,
    project_id: String,
    onto: String,
    todo: Vec<RebaseTodoEntry>,
) -> Result<String> {
    let entries: Vec<(String, String)> = todo
        .into_iter()
        .map(|entry| (entry.action, entry.hash))
        .collect();
    in_project(&state, &project_id, move |root| {
        git::git_rebase_interactive(root, &onto, &entries)
    })
    .await
}

#[tauri::command]
pub async fn get_git_rebase_commits(
    state: State<'_, AppState>,
    project_id: String,
    onto: String,
) -> Result<Vec<GitCommit>> {
    in_project(&state, &project_id, move |root| {
        git::project_rebase_commits(root, &onto)
    })
    .await
}

#[tauri::command]
pub async fn git_branch_create(
    state: State<'_, AppState>,
    project_id: String,
    name: String,
    start_point: Option<String>,
    checkout: bool,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_branch_create(root, &name, start_point.as_deref(), checkout)
    })
    .await
}

#[tauri::command]
pub async fn git_tag_create(
    state: State<'_, AppState>,
    project_id: String,
    name: String,
    target: Option<String>,
    message: Option<String>,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_tag_create(root, &name, target.as_deref(), message.as_deref())
    })
    .await
}

#[tauri::command]
pub async fn git_branch_rename(
    state: State<'_, AppState>,
    project_id: String,
    from: String,
    to: String,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_branch_rename(root, &from, &to)
    })
    .await
}

#[tauri::command]
pub async fn git_branch_delete(
    state: State<'_, AppState>,
    project_id: String,
    branch: String,
    remote: bool,
    force: Option<bool>,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_branch_delete(root, &branch, remote, force.unwrap_or(false))
    })
    .await
}

#[tauri::command]
pub async fn git_set_upstream(
    state: State<'_, AppState>,
    project_id: String,
    branch: String,
    upstream: String,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_set_upstream(root, &branch, &upstream)
    })
    .await
}

#[tauri::command]
pub async fn git_push_branch(
    state: State<'_, AppState>,
    project_id: String,
    branch: String,
    remote: String,
    set_upstream: bool,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_push_branch(root, &branch, &remote, set_upstream)
    })
    .await
}

#[tauri::command]
pub async fn git_operation_abort(
    state: State<'_, AppState>,
    project_id: String,
    operation: String,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_operation_abort(root, &operation)
    })
    .await
}

#[tauri::command]
pub async fn git_operation_continue(
    state: State<'_, AppState>,
    project_id: String,
    operation: String,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_operation_continue(root, &operation)
    })
    .await
}

#[tauri::command]
pub async fn git_stash_push(
    state: State<'_, AppState>,
    project_id: String,
    message: Option<String>,
    include_untracked: bool,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_stash_push(root, message.as_deref(), include_untracked)
    })
    .await
}

#[tauri::command]
pub async fn git_stash_apply(
    state: State<'_, AppState>,
    project_id: String,
    stash: String,
    hash: String,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_stash_apply(root, &stash, &hash)
    })
    .await
}

#[tauri::command]
pub async fn git_stash_pop(
    state: State<'_, AppState>,
    project_id: String,
    stash: String,
    hash: String,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_stash_pop(root, &stash, &hash)
    })
    .await
}

#[tauri::command]
pub async fn git_stash_drop(
    state: State<'_, AppState>,
    project_id: String,
    stash: String,
    hash: String,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_stash_drop(root, &stash, &hash)
    })
    .await
}

#[tauri::command]
pub async fn git_init(state: State<'_, AppState>, project_id: String) -> Result<String> {
    in_project(&state, &project_id, git::git_init).await
}

#[tauri::command]
pub async fn git_clone(state: State<'_, AppState>, url: String, path: String) -> Result<Project> {
    let destination = PathBuf::from(&path);
    let target = destination.clone();
    blocking(move || git::git_clone(&url, &target)).await?;
    let canonical = destination.canonicalize().unwrap_or(destination);
    state.db.upsert_project(&canonical.to_string_lossy())
}

#[tauri::command]
pub async fn git_tag_delete(
    state: State<'_, AppState>,
    project_id: String,
    name: String,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_tag_delete(root, &name)
    })
    .await
}

#[tauri::command]
pub async fn git_tag_push(
    state: State<'_, AppState>,
    project_id: String,
    remote: String,
    name: String,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_tag_push(root, &remote, &name)
    })
    .await
}

#[tauri::command]
pub async fn git_submodule_update(
    state: State<'_, AppState>,
    project_id: String,
    path: Option<String>,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_submodule_update(root, path.as_deref())
    })
    .await
}

#[tauri::command]
pub async fn git_pull_request_url(
    state: State<'_, AppState>,
    project_id: String,
    remote: String,
    branch: String,
) -> Result<String> {
    in_project(&state, &project_id, move |root| {
        git::git_pull_request_url(root, &remote, &branch)
    })
    .await
}

#[tauri::command]
pub fn open_external_url(url: String) -> Result<()> {
    // Only allow web links through the OS opener. This blocks `file:`,
    // `javascript:`, and custom protocol handlers.
    let parsed =
        reqwest::Url::parse(url.trim()).map_err(|_| AppError::msg("invalid URL".to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(AppError::msg(
            "only http(s) links can be opened".to_string(),
        ));
    }
    let url = parsed.to_string();
    let status = {
        #[cfg(target_os = "macos")]
        {
            std::process::Command::new("open").arg(&url).status()
        }
        #[cfg(target_os = "windows")]
        {
            // Hands the URL straight to ShellExecute. Going through `cmd /C
            // start` would let cmd.exe interpret `&` and `|`, which are valid
            // in a URL's query string, as command separators.
            std::process::Command::new("rundll32")
                .args(["url.dll,FileProtocolHandler", &url])
                .status()
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            std::process::Command::new("xdg-open").arg(&url).status()
        }
    };
    match status {
        Ok(status) if status.success() => Ok(()),
        Ok(_) => Err(AppError::msg(format!("could not open {url}"))),
        Err(error) => Err(AppError::msg(error.to_string())),
    }
}

/// Adds a single file to the asset-protocol scope so the webview may load it.
/// Only paths the user picked through the OS dialog (or that are already saved
/// in settings) reach this, so the scope never widens to the whole filesystem.
pub fn allow_asset_path(app: &AppHandle, path: &str) {
    let path = path.trim();
    if path.is_empty() {
        return;
    }
    if let Err(error) = app.asset_protocol_scope().allow_file(Path::new(path)) {
        log::warn!("could not allow asset path {path}: {error}");
    }
}

/// Opens a native file picker for a background image or sound and grants the
/// chosen file access to the asset protocol. The grant happens only after the
/// user confirms a file, so a compromised webview cannot widen the scope.
#[tauri::command]
pub async fn pick_asset_file(app: AppHandle, kind: String) -> Result<Option<String>> {
    // `blocking_pick_file` waits for the dialog and must not run on the main
    // thread, which is where synchronous commands run.
    blocking(move || pick_asset_file_blocking(&app, &kind)).await
}

fn pick_asset_file_blocking(app: &AppHandle, kind: &str) -> Result<Option<String>> {
    let (title, extensions): (&str, &[&str]) = match kind {
        "sound" => (
            "Select sound file",
            &[
                "mp3", "wav", "ogg", "oga", "m4a", "flac", "aac", "opus", "webm",
            ],
        ),
        _ => (
            "Select background image",
            &["png", "jpg", "jpeg", "webp", "gif", "bmp", "avif", "svg"],
        ),
    };
    let picked = app
        .dialog()
        .file()
        .set_title(title)
        .add_filter(title, extensions)
        .blocking_pick_file();
    let Some(file_path) = picked else {
        return Ok(None);
    };
    let path = file_path
        .into_path()
        .map_err(|error| AppError::msg(error.to_string()))?;
    allow_asset_path(app, &path.to_string_lossy());
    Ok(Some(path.to_string_lossy().to_string()))
}

fn open_shadow(state: &AppState, project_id: &str) -> Result<Arc<ShadowRepo>> {
    let project = state.db.get_project(project_id)?;
    Ok(Arc::new(ShadowRepo::open(
        &state.data_dir,
        project_id,
        Path::new(&project.path),
    )?))
}

/// Resolving a session's changes can stage the whole project in the shadow
/// repository, so it runs off the main thread.
#[tauri::command]
pub async fn get_session_changes(app: AppHandle, session_id: String) -> Result<Vec<FileChange>> {
    blocking(move || session_changes_resolved(&app.state::<AppState>(), &session_id)).await
}

#[tauri::command]
pub async fn get_file_diff(app: AppHandle, session_id: String, path: String) -> Result<FileDiff> {
    blocking(move || session_file_diff(&app.state::<AppState>(), &session_id, &path)).await
}

fn session_file_diff(state: &AppState, session_id: &str, path: &str) -> Result<FileDiff> {
    let session = state.db.get_session(session_id)?;
    let project = state.db.get_project(&session.project_id)?;
    let base = state.db.session_base_commit(session_id)?;
    let change = session_changes_resolved(state, session_id)?
        .into_iter()
        .find(|change| change.path == path);
    let old = match base {
        Some(base) => open_shadow(state, &session.project_id)?.side_at(&base, path),
        None => git::DiffSide::Missing,
    };
    let entry = git::project_entry(Path::new(&project.path), path)?;
    let mut diff = git::build_file_diff(path, old, git::worktree_side(&entry));
    // Keep the counts and status the session's change list shows.
    if let Some(change) = change {
        diff.additions = change.additions;
        diff.deletions = change.deletions;
        diff.status = change.status;
    }
    Ok(diff)
}

/// Reads rule files and resolves the session's changes (which can stage the
/// whole project in the shadow repository), so it runs off the main thread.
#[tauri::command]
pub async fn get_project_rules(
    app: AppHandle,
    project_id: String,
    session_id: Option<String>,
) -> Result<Vec<ProjectRule>> {
    blocking(move || {
        collect_project_rules(&app.state::<AppState>(), &project_id, session_id.as_deref())
    })
    .await
}

fn collect_project_rules(
    state: &AppState,
    project_id: &str,
    session_id: Option<&str>,
) -> Result<Vec<ProjectRule>> {
    let project = state.db.get_project(&project_id)?;
    let project_root = Path::new(&project.path);
    let mut rules: Vec<ProjectRule> = Vec::new();

    let mut global_candidates = vec![state.data_dir.join("AGENTS.md")];
    global_candidates.extend(home_rule_files(|key| std::env::var_os(key)));
    for global in global_candidates {
        if let Ok(content) = std::fs::read_to_string(&global) {
            if !content.trim().is_empty() {
                rules.push(ProjectRule {
                    path: global.display().to_string(),
                    scope: "global".to_string(),
                    content,
                });
                break;
            }
        }
    }

    let root_rule = project_root.join("AGENTS.md");
    if let Ok(content) = std::fs::read_to_string(&root_rule) {
        if !content.trim().is_empty() {
            rules.push(ProjectRule {
                path: root_rule.display().to_string(),
                scope: "project".to_string(),
                content,
            });
        }
    }

    if let Some(session_id) = session_id {
        let changes = session_changes_resolved(state, session_id).unwrap_or_default();
        let paths: Vec<&str> = changes.iter().map(|change| change.path.as_str()).collect();
        for directory in nested_rule_directories(project_root, &paths) {
            let candidate = directory.join("AGENTS.md");
            if rules.iter().any(|rule| Path::new(&rule.path) == candidate) {
                continue;
            }
            if let Ok(content) = std::fs::read_to_string(&candidate) {
                if !content.trim().is_empty() {
                    rules.push(ProjectRule {
                        path: candidate.display().to_string(),
                        scope: "nested".to_string(),
                        content,
                    });
                }
            }
        }
    }

    Ok(rules)
}

/// Where a global rule file may sit in the user's home folder. Windows names
/// that folder in `USERPROFILE` and normally leaves `HOME` unset.
fn home_rule_files(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Vec<PathBuf> {
    let Some(home) = var("HOME").or_else(|| var("USERPROFILE")).map(PathBuf::from) else {
        return Vec::new();
    };
    vec![
        home.join(".config/pumr/AGENTS.md"),
        home.join(".pumr/AGENTS.md"),
    ]
}

/// The directories between the project root and each changed file, ordered
/// from least to most specific: the prompt tells the model that the last rule
/// file listed wins on conflict.
fn nested_rule_directories(project_root: &Path, changed: &[&str]) -> Vec<PathBuf> {
    let mut directories: Vec<PathBuf> = Vec::new();
    for path in changed {
        let mut current = project_root.join(path);
        current.pop();
        while current.starts_with(project_root) && current != *project_root {
            if !directories.contains(&current) {
                directories.push(current.clone());
            }
            if !current.pop() {
                break;
            }
        }
    }
    directories.sort_by(|left, right| {
        left.components()
            .count()
            .cmp(&right.components().count())
            .then_with(|| left.cmp(right))
    });
    directories
}

fn resolve_provider_preset(state: &AppState, model: &str, provider: String) -> String {
    if provider != "auto:value" {
        return provider;
    }
    best_value_provider(state, model).unwrap_or(provider)
}

fn best_value_provider(state: &AppState, model: &str) -> Option<String> {
    let endpoints = state.cached_endpoints(model)?;
    endpoints
        .iter()
        .filter(|endpoint| !endpoint.blocked)
        .filter_map(|endpoint| {
            let throughput = endpoint.throughput_last_30m?;
            let price = (endpoint.prompt_price_per_m + endpoint.completion_price_per_m) / 2.0;
            (throughput > 0.0 && price > 0.0)
                .then_some((endpoint.provider_slug.clone(), price / throughput))
        })
        .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(slug, _)| slug)
}

/// Returns the session's frozen change set. Sessions that predate per-session
/// tracking have no record yet; derive one once and pin it to a snapshot so it
/// can never drift into another session's working-tree edits.
fn session_changes_resolved(state: &AppState, session_id: &str) -> Result<Vec<FileChange>> {
    let session = state.db.get_session(session_id)?;
    if let Some(changes) = running_session_changes(state, &session) {
        return Ok(changes);
    }
    if let Some((changes, _)) = state.db.session_changes_record(session_id)? {
        return Ok(changes);
    }
    let Some(base) = state.db.session_base_commit(session_id)? else {
        return Ok(Vec::new());
    };
    let shadow = open_shadow(state, &session.project_id)?;
    let changes = shadow.changes_since(&base)?;
    let boundary = shadow.snapshot("baseline").ok();
    state
        .db
        .set_session_changes_record(session_id, &changes, boundary.as_deref())?;
    Ok(changes)
}

/// The change set of a session whose turn is still running, as it stands now:
/// the stored record only covers the turns that have finished. `None` when
/// nothing runs for the session.
fn running_session_changes(state: &AppState, session: &Session) -> Option<Vec<FileChange>> {
    let turn = state.running_turn_for(&session.id)?;
    // The turn of a chat outlasts the subagents that have reported back.
    if turn != session.id && session.agent_status.as_deref() != Some("running") {
        return None;
    }
    let base = state
        .db
        .latest_user_message(&session.id)
        .ok()??
        .base_commit?;
    let shadow = open_shadow(state, &session.project_id).ok()?;
    agent::live_changes(&state.db, &shadow, &session.id, &base, false)
}

/// Restoring files stages and checks out the whole project in the shadow
/// repository, so it runs off the main thread.
#[tauri::command]
pub async fn revert_to_message(
    app: AppHandle,
    message_id: String,
    restore_files: bool,
) -> Result<RevertResult> {
    blocking(move || {
        revert_to_message_blocking(&app.state::<AppState>(), &message_id, restore_files)
    })
    .await
}

fn revert_to_message_blocking(
    state: &AppState,
    message_id: &str,
    restore_files: bool,
) -> Result<RevertResult> {
    let message = state.db.get_message(message_id)?;
    if message.role != "user" {
        return Err(AppError::msg("Only user prompts can be reverted to."));
    }
    // A running turn would keep writing into the transcript and the files
    // this takes back: the session's own, one driving it, or a subagent's.
    let running = state.running_turns();
    if state.running_turn_for(&message.session_id).is_some()
        || state
            .db
            .session_tree(&message.session_id)?
            .iter()
            .any(|id| running.contains(id))
    {
        return Err(AppError::msg("Stop the running turn before reverting."));
    }
    // A compaction stores its checkpoint for the messages it started from.
    // With those gone, the checkpoint would cover the prompt that is sent
    // next and all after it, and the model would never see them.
    if state
        .db
        .session_tree(&message.session_id)?
        .iter()
        .any(|id| state.is_registered(&compaction_cancel_key(id)))
    {
        return Err(AppError::msg(
            "Wait for the compaction to finish before reverting.",
        ));
    }
    let session = state.db.get_session(&message.session_id)?;
    let mut restored = Vec::new();
    if restore_files {
        if let Some(base) = message.base_commit.as_deref() {
            let shadow = open_shadow(state, &session.project_id)?;
            restored = shadow.restore_to(base)?;
        }
    }
    state
        .db
        .delete_messages_from(&message.session_id, message.seq)?;
    state.db.clear_session_changes(&message.session_id)?;
    // What the agent proposed for the memory after this prompt goes with it.
    state
        .db
        .withdraw_memory_suggestions(&message.session_id, message.created_at)?;
    Ok(RevertResult {
        prompt: message.content,
        restored_files: restored,
    })
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn send_message(
    state: State<'_, AppState>,
    session_id: String,
    content: String,
    model: String,
    reasoning_effort: Option<String>,
    provider: Option<String>,
    attachments: Option<Vec<Attachment>>,
    mentions: Option<Vec<Mention>>,
    prompt_id: Option<String>,
    resume: Option<bool>,
    request_id: Option<String>,
    channel: Channel<RoutedEvent>,
) -> Result<Message> {
    // Tauri delivers an invoke again when its IPC fetch fails (a webview
    // reload mid-turn does that). The repeat waits for the original instead of
    // starting a second turn, which would cancel the running one and resolve
    // its pending permission prompts as denied.
    let publish = match request_id.as_deref().map(|id| state.sends.claim(id)) {
        Some(SendClaim::Duplicate(mut original)) => {
            let outcome = original
                .wait_for(Option::is_some)
                .await
                .ok()
                .and_then(|outcome| (*outcome).clone());
            return match outcome {
                Some(outcome) => outcome.map_err(AppError::msg),
                None => Err(AppError::msg(
                    "The original request ended without a result.",
                )),
            };
        }
        Some(SendClaim::First(publish)) => Some(publish),
        None => None,
    };
    // Everything the turn emits goes through `events`, so `attach_session` can
    // move the stream to a new channel if the webview reloads mid-turn. It is
    // registered before anything slow (the catalog, the project snapshot), so
    // Stop and a reloaded page reach the turn from its start.
    let events = SwappableSink::new(channel_sink(channel));
    let registration = state.register_turn(&session_id, events.clone());
    let cancel = registration.token();
    state.load_catalog().await;
    let result = run_send_message(
        state,
        session_id,
        content,
        model,
        reasoning_effort,
        provider,
        attachments,
        mentions,
        prompt_id,
        resume,
        events,
        cancel,
    )
    .await;
    // Unregisters this turn, but never a newer one that replaced it.
    drop(registration);
    if let Some(publish) = publish {
        publish.send_replace(Some(match &result {
            Ok(message) => Ok(message.clone()),
            Err(error) => Err(error.to_string()),
        }));
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn run_send_message(
    state: State<'_, AppState>,
    session_id: String,
    content: String,
    model: String,
    reasoning_effort: Option<String>,
    provider: Option<String>,
    attachments: Option<Vec<Attachment>>,
    mentions: Option<Vec<Mention>>,
    prompt_id: Option<String>,
    resume: Option<bool>,
    events: SwappableSink,
    cancel: tokio_util::sync::CancellationToken,
) -> Result<Message> {
    let setup = prepare_turn(
        &state,
        &session_id,
        content,
        &model,
        reasoning_effort,
        provider,
        attachments,
        mentions,
        resume,
    )?;

    let sink = events.sink();
    let mode = config::resolve_mode(&setup.settings, setup.session.mode_id.as_deref());
    let file_ignore = Arc::new(FileIgnoreConfig::from_settings(&setup.settings));

    let (context, mcp_manager) = assemble_turn_context(
        &state,
        &setup.settings,
        &session_id,
        &setup.project_root,
        setup.shadow.clone(),
        &mode,
        &setup.mentions,
        cancel.clone(),
        &sink,
        file_ignore.clone(),
    )
    .await;

    // From here on the turn counts as running: if the app closes before it
    // ends, the next start finds the mark and the chat offers to continue.
    let mut running = RunningTurn::begin(state.db.clone(), &session_id)?;

    if !setup.resume {
        let context = with_called_prompt(context, &setup.settings, prompt_id.as_deref());
        append_user_message(&state, &session_id, &setup, &context)?;
    }

    // A new turn (message or resume) cancels any pending limit notice.
    if setup.session.limit_reached {
        state.db.set_session_limit_reached(&session_id, false)?;
    }

    let rules = if mode.include_project_rules {
        collect_project_rules(&state, &setup.project.id, Some(&session_id)).unwrap_or_default()
    } else {
        Vec::new()
    };
    let skills = if mode.include_global_prompts {
        crate::discovery::skill_catalog(
            &setup.settings.integrations.skill_folders,
            &setup.settings.integrations.skills_disabled,
            &setup.settings.integrations.skills_disabled_items,
            setup.settings.integrations.skills_auto_discovery,
            &state.marketplace.installed_skill_dirs(),
        )
    } else {
        Vec::new()
    };
    // Every session of a chat (subagents included) shares the root session's
    // scratch folder, like its chat-scoped permission grants.
    let scratch_dir = state.permissions.ensure_scratch_dir(
        setup
            .session
            .parent_session_id
            .as_deref()
            .unwrap_or(&session_id),
    );
    let cached_model = state
        .cached_models()
        .and_then(|models| models.into_iter().find(|entry| entry.id == model));
    let mut facts = crate::environment::detect(&setup.project_root);
    // The variables the user gave the project's commands, so the agent does
    // not set them again or go looking for the toolchain they point to.
    facts.variables = crate::project_env::describe(
        &state.permissions.project_environment(&setup.project_root),
        crate::shell_env::command_var("PATH")
            .and_then(|path| path.into_string().ok())
            .as_deref(),
    );
    let system_prompt = build_system_prompt(
        &setup.settings,
        &setup.session,
        &mode,
        &mcp_manager,
        &rules,
        &skills,
        &setup.project_root,
        scratch_dir.as_deref(),
        &facts,
        crate::environment::is_guided(cached_model.as_ref()),
    );
    let fallback_pricing = cached_model.as_ref().map(|entry| {
        (
            entry.prompt_price_per_m / 1_000_000.0,
            entry.completion_price_per_m / 1_000_000.0,
        )
    });
    let context_length = cached_model
        .as_ref()
        .map(|entry| entry.context_length)
        .unwrap_or(0);

    let request = TurnRequest {
        hooks: crate::hooks::Hooks::for_project(&setup.settings.hooks, &setup.project_root)
            .with_environment(state.permissions.project_environment(&setup.project_root)),
        model: model.clone(),
        reasoning_effort: setup.reasoning,
        provider: setup.selected_provider,
        system_prompt,
        session_id: session_id.clone(),
        conversation_id: setup
            .session
            .parent_session_id
            .clone()
            .unwrap_or_else(|| session_id.clone()),
        project_id: setup.project.id.clone(),
        depth: 0,
        project_root: setup.project_root,
        extra_folders: setup
            .settings
            .permissions
            .extra_folders
            .iter()
            .map(PathBuf::from)
            .collect(),
        file_ignore,
        context_length,
        auto_compact_threshold: setup.settings.model.auto_compact_threshold,
        auto_compact_max_tokens: setup.settings.model.auto_compact_max_tokens,
        max_tool_iterations: setup.settings.model.max_tool_iterations,
        auto_continue: setup.session.auto_continue
            || setup.settings.model.auto_continue_all_sessions,
        fallback_pricing,
        base_commit: setup.base_commit,
        resume: setup.resume,
        plan_only: mode.plan_only,
        read_only: mode.read_only,
        mcp_progressive_disclosure: setup.settings.integrations.mcp_progressive_disclosure,
        skills,
        prompt_caching: setup.settings.model.prompt_caching,
        subagent_model: setup
            .settings
            .model
            .subagent_model
            .clone()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| model.clone()),
        compaction_model: setup
            .settings
            .model
            .compaction_model
            .clone()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| model.clone()),
        completion_checks: if setup.settings.model.verify_before_finish {
            facts.checks
        } else {
            Vec::new()
        },
        memory: (setup.settings.memory.memory_enabled && mode.include_global_prompts).then(|| {
            crate::memory::Offer {
                suggestions: setup.settings.memory.memory_suggestions,
                entries: setup.settings.memory.memories.clone(),
            }
        }),
        cancel: cancel.clone(),
    };
    let deps = TurnDeps {
        db: state.db.clone(),
        shadow: setup.shadow,
        processes: state.processes.clone(),
        files: state.files.clone(),
        broker: state.broker.clone(),
        questions: state.questions.clone(),
        model_choices: state.model_choices.clone(),
        models: Arc::new(state.cached_models().unwrap_or_default()),
        permissions: state.permissions.clone(),
        client: setup.client,
        http: state.http.clone(),
        mcp: mcp_manager,
    };

    let result = {
        let _keep_awake = state.power.acquire(&request.conversation_id);
        let mut woke = state.sleep.subscribe();
        let mut cut_off = false;
        let turn = agent::run_turn(&deps, request, sink.clone());
        tokio::pin!(turn);
        loop {
            tokio::select! {
                result = &mut turn => break result.map(|turn| (turn, cut_off)),
                Ok(()) = woke.changed() => {
                    // A reply that was on its way when the machine went to
                    // sleep never arrives: the connection is gone, often
                    // without an error. Tools and open prompts are local and
                    // carry on, so only a waiting request ends the turn.
                    if deps.client.is_streaming() && !cancel.is_cancelled() {
                        cut_off = true;
                        state.stop_session(&session_id);
                    }
                }
            }
        }
    };

    let send = |event: StreamEvent| {
        (sink)(RoutedEvent {
            session_id: session_id.clone(),
            event,
        });
    };

    match result {
        Ok((turn, cut_off)) => {
            state.db.add_session_usage(
                &session_id,
                turn.usage.cost,
                turn.usage.prompt_tokens,
                turn.usage.completion_tokens,
                turn.usage.cached_tokens,
            )?;
            // Stopped above because the machine slept, or the connection that
            // broke in its sleep failed before the wake was noticed.
            let failed_on_wake = turn.error.is_some() && (cut_off || state.sleep.just_woke());
            if failed_on_wake || (turn.cancelled && cut_off) {
                running.interrupted = true;
                send(StreamEvent::Interrupted {
                    message: turn.message.clone(),
                });
                return Ok(turn.message);
            }
            if let Some(error) = turn.error {
                send(StreamEvent::Error {
                    message: error.clone(),
                });
                return Err(AppError::msg(error));
            }
            if turn.limit_reached {
                state.db.set_session_limit_reached(&session_id, true)?;
                return Ok(turn.message);
            }
            let session = state.db.get_session(&session_id)?;
            if turn.cancelled {
                send(StreamEvent::Stopped {
                    message: turn.message.clone(),
                });
                return Ok(turn.message);
            }
            send(StreamEvent::Done {
                message: turn.message.clone(),
                session,
            });
            Ok(turn.message)
        }
        Err(error) => {
            send(StreamEvent::Error {
                message: error.to_string(),
            });
            Err(error)
        }
    }
}

/// Marks a chat turn as running in the database until it is dropped, however
/// the turn ends. A turn whose mark is still there on the next start of the
/// app was cut off by the app closing (see `Db::migrate`).
struct RunningTurn {
    db: Arc<Db>,
    session_id: String,
    /// Set when the turn is cut off while the app keeps running.
    interrupted: bool,
}

impl RunningTurn {
    fn begin(db: Arc<Db>, session_id: &str) -> Result<Self> {
        db.begin_turn(session_id)?;
        Ok(Self {
            db,
            session_id: session_id.to_string(),
            interrupted: false,
        })
    }
}

impl Drop for RunningTurn {
    fn drop(&mut self) {
        if let Err(error) = self.db.end_turn(&self.session_id, self.interrupted) {
            log::warn!("could not end the turn of {}: {error}", self.session_id);
        }
    }
}

/// Everything `send_message` resolves before it starts assembling the turn.
struct TurnSetup {
    settings: Settings,
    client: LlmClient,
    session: Session,
    project: Project,
    project_root: PathBuf,
    content: String,
    attachments: Vec<Attachment>,
    mentions: Vec<Mention>,
    resume: bool,
    reasoning: Option<String>,
    selected_provider: Option<String>,
    shadow: Arc<ShadowRepo>,
    base_commit: String,
}

#[allow(clippy::too_many_arguments)]
fn prepare_turn(
    state: &AppState,
    session_id: &str,
    content: String,
    model: &str,
    reasoning_effort: Option<String>,
    provider: Option<String>,
    attachments: Option<Vec<Attachment>>,
    mentions: Option<Vec<Mention>>,
    resume: Option<bool>,
) -> Result<TurnSetup> {
    let attachments = attachments.unwrap_or_default();
    let mentions = mentions.unwrap_or_default();
    let resume = resume.unwrap_or(false);
    let settings = state.settings();
    let client = state.llm();
    client.keys.require(model)?;

    let session = state.db.get_session(session_id)?;
    let project = state.db.get_project(&session.project_id)?;
    let project_root = PathBuf::from(&project.path);
    if !project_root.is_dir() {
        return Err(AppError::msg(format!(
            "Project folder no longer exists: {}",
            project.path
        )));
    }

    let reasoning = reasoning_effort
        .filter(|value| !value.trim().is_empty())
        .or_else(|| session.reasoning_effort.clone())
        .or_else(|| settings.model.default_reasoning_effort.clone());
    // Routing only means something on OpenRouter; direct models have none.
    let selected_provider = provider
        .filter(|value| !value.trim().is_empty())
        .or_else(|| session.provider.clone())
        .filter(|_| catalog::provider_of(model).kind == ProviderKind::OpenRouter)
        .map(|value| resolve_provider_preset(state, model, value));

    let shadow = Arc::new(ShadowRepo::open(
        &state.data_dir,
        &project.id,
        &project_root,
    )?);
    let base_commit = if resume {
        // Reuse the snapshot of the prompt this turn is continuing so the
        // change summary still covers everything since that prompt.
        state
            .db
            .latest_user_message(session_id)?
            .and_then(|message| message.base_commit)
            .unwrap_or_default()
    } else {
        shadow.snapshot(&format!("before: {}", truncate_title(&content)))?
    };

    Ok(TurnSetup {
        settings,
        client,
        session,
        project,
        project_root,
        content,
        attachments,
        mentions,
        resume,
        reasoning,
        selected_provider,
        shadow,
        base_commit,
    })
}

/// Resolves @mentions and mode-bundled skills/MCP servers into the per-message
/// context, connecting any MCP servers they reference.
#[allow(clippy::too_many_arguments)]
async fn assemble_turn_context(
    state: &AppState,
    settings: &Settings,
    session_id: &str,
    project_root: &Path,
    shadow: Arc<ShadowRepo>,
    mode: &config::Mode,
    mentions: &[Mention],
    cancel: tokio_util::sync::CancellationToken,
    sink: &EventSink,
    file_ignore: Arc<FileIgnoreConfig>,
) -> (String, Arc<McpManager>) {
    let mut context = String::new();
    let mut mcp_servers: Vec<String> = Vec::new();
    let approval_cancel = cancel.clone();
    if !mentions.is_empty() {
        let mut mention_runtime = ToolRuntime {
            call_id: "mention".to_string(),
            project_root: project_root.to_path_buf(),
            permissions: state.permissions.clone(),
            file_ignore,
            session_id: session_id.to_string(),
            conversation_id: session_id.to_string(),
            shadow,
            processes: state.processes.clone(),
            files: state.files.clone(),
            broker: state.broker.clone(),
            questions: state.questions.clone(),
            http: state.http.clone(),
            mcp: None,
            skills: Vec::new(),
            justification: None,
            vision: false,
            read_only: false,
            plan_only: false,
            cancel,
            emit: sink.clone(),
        };
        let resolution = mentions::resolve(
            &mut mention_runtime,
            settings,
            mentions,
            &state.marketplace.installed_skill_dirs(),
        )
        .await;
        context = resolution.context;
        mcp_servers = resolution.mcp_servers;
    }

    // Modes bundle skills and MCP servers that apply automatically.
    let installed_skill_dirs = state.marketplace.installed_skill_dirs();
    for server in &mode.mcp_servers {
        let name = server.trim();
        if !name.is_empty() && !mcp_servers.iter().any(|entry| entry == name) {
            mcp_servers.push(name.to_string());
        }
    }
    for skill in &mode.skills {
        if skill.trim().is_empty() {
            continue;
        }
        if !context.is_empty() {
            context.push_str("\n\n");
        }
        context.push_str(&mentions::resolve_skill(
            settings,
            skill,
            &installed_skill_dirs,
        ));
    }

    let mut mcp_errors: Vec<String> = Vec::new();
    // Those of the errors the user did not cause by declining a server.
    let mut mcp_issues: Vec<String> = Vec::new();
    let mut configs = Vec::new();
    if !mcp_servers.is_empty() {
        let available = crate::discovery::discover_mcp_servers(
            &settings.integrations.mcp_folders,
            &settings.integrations.mcp_disabled,
            &settings.integrations.mcp_disabled_servers,
            settings.integrations.mcp_auto_discovery,
            &state.marketplace.installed_mcp_files(),
        );
        for name in &mcp_servers {
            match available.iter().find(|config| &config.name == name) {
                Some(config) if state.mcp.is_approved(session_id, config) => {
                    configs.push(config.clone());
                }
                Some(config) => {
                    // Starting a server spawns a process or opens a network
                    // connection, so require explicit user approval and show the
                    // exact command/URL and where it came from.
                    let description = match (&config.command, &config.url) {
                        (Some(command), _) => {
                            let args = config.args.join(" ");
                            if args.is_empty() {
                                command.clone()
                            } else {
                                format!("{command} {args}")
                            }
                        }
                        (None, Some(url)) => url.clone(),
                        _ => continue,
                    };
                    let allowed = state
                        .broker
                        .ask(
                            crate::broker::PermissionPrompt {
                                kind: "command".to_string(),
                                operation: crate::broker::PermissionOperation::McpStart,
                                // Where a local server is started.
                                cwd: Some(
                                    project_root
                                        .canonicalize()
                                        .unwrap_or_else(|_| project_root.to_path_buf()),
                                ),
                                project_root: project_root.to_path_buf(),
                                title: format!("Start MCP server '{}'?", config.name),
                                detail: format!(
                                    "The assistant wants to start MCP server '{}' configured in {}.",
                                    config.name, config.source
                                ),
                                command: Some(description),
                                path: None,
                                folder: None,
                                url: config.url.clone(),
                                suggested_rule: None,
                                segments: Vec::new(),
                                risk: None,
                                scope_options: Vec::new(),
                                folders: Vec::new(),
                                hosts: Vec::new(),
                                grant_session_id: session_id.to_string(),
                                mcp_tool: None,
                                secret_folders: Vec::new(),
                                justification: None,
                            },
                            &approval_cancel,
                            session_id,
                            sink,
                        )
                        .await
                        .allowed;
                    if allowed {
                        // Remembered for this chat, for exactly this command,
                        // environment and URL.
                        state.mcp.approve(session_id, config);
                        configs.push(config.clone());
                    } else {
                        mcp_errors.push(format!(
                            "MCP server '{}' was not approved and was skipped.",
                            config.name
                        ));
                    }
                }
                None => {
                    let error = format!(
                        "No MCP server named '{name}' was found in the configured sources."
                    );
                    mcp_issues.push(error.clone());
                    mcp_errors.push(error);
                }
            }
        }
    }
    let emit = |event: StreamEvent| {
        (sink)(RoutedEvent {
            session_id: session_id.to_string(),
            event,
        })
    };
    // Reuses the servers of the session's previous turn when they still match,
    // and stops them when this turn needs none. A server can take its time to
    // start, so the chat says which one it waits for, and Stop gives up the
    // wait: dropping the connection stops what it had started.
    let starting = |server: &str| {
        emit(StreamEvent::McpStarting {
            server: server.to_string(),
        })
    };
    let mcp_manager = tokio::select! {
        biased;
        _ = approval_cancel.cancelled() => Arc::new(McpManager::empty()),
        manager = state.mcp.manager(session_id, configs, project_root, &starting) => manager,
    };
    mcp_issues.extend(mcp_manager.errors.iter().cloned());
    mcp_errors.extend(mcp_manager.errors.iter().cloned());
    if !mcp_servers.is_empty() {
        // The model reads the errors below; the user is told here.
        emit(StreamEvent::McpReady { issues: mcp_issues });
    }
    if !mcp_errors.is_empty() {
        context.push_str("\n\n## MCP connection issues\n");
        for error in &mcp_errors {
            context.push_str(&format!("- {error}\n"));
        }
    }

    (context, mcp_manager)
}

/// What tells the model how to use a prompt the user called with a slash
/// command; the prompt's own text follows it.
const CALLED_PROMPT_NOTE: &str = "The user called this prompt of theirs with a slash command. Follow it for this message. What they wrote after the command says what to apply it to; if they wrote nothing, apply it to the work of this session, or to the uncommitted changes of the project when the session has changed nothing yet.";

/// Adds the prompt of "Your prompts" that a message calls with its slash
/// command (`/code-review`) to the context its @mentions resolved to. Such a
/// prompt applies to that one message and is never part of the system prompt.
fn with_called_prompt(mut context: String, settings: &Settings, prompt_id: Option<&str>) -> String {
    let called = prompt_id.and_then(|id| {
        settings
            .prompts
            .user_system_prompts
            .iter()
            .find(|prompt| prompt.id == id && !prompt.prompt.trim().is_empty())
    });
    if let Some(prompt) = called {
        if !context.is_empty() {
            context.push_str("\n\n");
        }
        context.push_str(&format!(
            "## Prompt: {}\n\n{CALLED_PROMPT_NOTE}\n\n{}",
            prompt.name.trim(),
            prompt.prompt.trim()
        ));
    }
    context
}

/// Persists the user message for a turn and derives a session title from it on
/// the first message.
fn append_user_message(
    state: &AppState,
    session_id: &str,
    setup: &TurnSetup,
    context: &str,
) -> Result<()> {
    let user_message = state.db.append_message(
        session_id,
        NewMessage::user(
            &setup.content,
            context,
            Some(&setup.base_commit),
            &setup.attachments,
            &setup.mentions,
        ),
    )?;

    if setup.session.title == DEFAULT_SESSION_TITLE {
        let title = truncate_title(&user_message.content);
        if !title.trim().is_empty() {
            state.db.update_session(
                session_id,
                Some(&title),
                None,
                None,
                None,
                None,
                None,
                None,
            )?;
        }
    }
    Ok(())
}

/// The language the user wants every reply in, when they picked one.
fn reply_language(settings: &Settings) -> Option<&str> {
    settings
        .appearance
        .reply_language
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// Assembles the system prompt for a turn from the session prompt, global
/// prompts, the selected mode, reply language, project rules and MCP tools.
#[allow(clippy::too_many_arguments)]
fn build_system_prompt(
    settings: &Settings,
    session: &Session,
    mode: &config::Mode,
    mcp_manager: &McpManager,
    rules: &[ProjectRule],
    skills: &[crate::models::SkillEntry],
    project_root: &Path,
    scratch_dir: Option<&Path>,
    facts: &crate::environment::ProjectFacts,
    guided: bool,
) -> String {
    let mut system_prompt = session
        .system_prompt
        .clone()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| settings.prompts.default_system_prompt.clone());

    if mode.include_global_prompts {
        for (enabled, prompt) in [
            (
                settings.prompts.security_system_prompt_enabled,
                &settings.prompts.security_system_prompt,
            ),
            (
                settings.prompts.testing_system_prompt_enabled,
                &settings.prompts.testing_system_prompt,
            ),
            (
                settings.prompts.architecture_system_prompt_enabled,
                &settings.prompts.architecture_system_prompt,
            ),
        ] {
            if enabled && !prompt.trim().is_empty() {
                system_prompt.push_str("\n\n");
                system_prompt.push_str(prompt);
            }
        }
    }

    // The user's own prompts are called per message with a slash command (see
    // `with_called_prompt`). Only the ones a mode names are part of its prompt.
    let mut added_user_prompts: Vec<&str> = Vec::new();
    for id in &mode.user_prompt_ids {
        if added_user_prompts.contains(&id.as_str()) {
            continue;
        }
        if let Some(prompt) = settings
            .prompts
            .user_system_prompts
            .iter()
            .find(|entry| &entry.id == id)
        {
            if !prompt.prompt.trim().is_empty() {
                system_prompt.push_str("\n\n");
                system_prompt.push_str(&prompt.prompt);
                added_user_prompts.push(id);
            }
        }
    }

    if !mode.system_prompt.trim().is_empty() {
        system_prompt.push_str("\n\n");
        system_prompt.push_str(&mode.system_prompt);
    }

    if let Some(language) = reply_language(settings) {
        system_prompt.push_str(&format!("\n\nAlways respond in {}.", language));
    }

    // Ahead of the environment section, which names the chat's own scratch
    // folder and the date: what every chat is sent alike stays together at
    // the start of the prompt, and the project's rules follow and win.
    if mode.include_global_prompts {
        system_prompt.push_str(&crate::memory::section(&settings.memory));
    }

    system_prompt.push_str(&crate::environment::section(
        project_root,
        scratch_dir,
        facts,
    ));

    if !rules.is_empty() {
        system_prompt.push_str("\n\n# Project rules\n");
        system_prompt.push_str(
            "The following rule files apply to this project. The most specific file is listed last and wins on conflict.\n",
        );
        for rule in rules {
            system_prompt.push_str(&format!(
                "\n## {} ({})\n{}\n",
                rule.scope, rule.path, rule.content
            ));
        }
    }

    if !mcp_manager.tools().is_empty() {
        system_prompt.push_str("\n\n# MCP tools\n");
        system_prompt.push_str(
            "These MCP servers are active for this message (from @mentions or the selected mode). Their tools are available; call them when they help complete the task.\n",
        );
        for tool in mcp_manager.tools() {
            system_prompt.push_str(&format!(
                "\n- {} (server: {}): {}",
                tool.exposed_name, tool.server, tool.description
            ));
        }
    }

    if !skills.is_empty() {
        system_prompt.push_str("\n\n# Skills\n");
        system_prompt.push_str(
            "The following skills are available. When one applies to the user's request, call the `skill` tool with its name to load the full instructions before proceeding. Do not load a skill that is not relevant.\n",
        );
        for skill in skills {
            let description = skill.description.trim();
            if description.is_empty() {
                system_prompt.push_str(&format!("\n- {}", skill.name));
            } else {
                system_prompt.push_str(&format!("\n- {}: {}", skill.name, description));
            }
        }
    }

    // Last, where it weighs most. Modes that do not change code have their
    // own instructions, and the bare mode is sent nothing it can do without.
    if mode.include_global_prompts && !mode.plan_only && !mode.read_only {
        system_prompt.push_str(&crate::environment::method_section(guided));
    }

    system_prompt
}

/// Key under which the manual compaction of `session_id` is registered while
/// it runs.
fn compaction_cancel_key(session_id: &str) -> String {
    format!("compact:{session_id}")
}

#[tauri::command]
pub async fn compact_session(
    state: State<'_, AppState>,
    session_id: String,
) -> Result<CompactResult> {
    let settings = state.settings();
    let session = state.db.get_session(&session_id)?;
    // A running turn builds its requests from the same messages.
    if state.running_turn_for(&session_id).is_some() {
        return Err(AppError::msg(
            "Wait for the running turn to finish before compacting.",
        ));
    }
    let configured = |value: &String| !value.trim().is_empty();
    let model = settings
        .model
        .compaction_model
        .clone()
        .filter(configured)
        .or_else(|| session.model.clone().filter(configured))
        .or_else(|| settings.model.default_model.clone().filter(configured))
        .ok_or_else(|| AppError::msg("No model configured. Pick a model before compacting."))?;
    state.load_catalog().await;
    let client = state.llm();
    client.keys.require(&model)?;
    let info = state
        .cached_models()
        .and_then(|models| models.into_iter().find(|entry| entry.id == model));

    let registration = state.register_cancel(&compaction_cancel_key(&session_id));
    let cancel = registration.token();
    let outcome = agent::compact_now(&agent::Compactor {
        db: &state.db,
        client: &client,
        session_id: &session_id,
        model: &model,
        context_length: info.as_ref().map_or(0, |entry| entry.context_length),
        fallback_pricing: info.as_ref().map(|entry| {
            (
                entry.prompt_price_per_m / 1_000_000.0,
                entry.completion_price_per_m / 1_000_000.0,
            )
        }),
        cancel: &cancel,
    })
    .await;
    drop(registration);

    match outcome? {
        agent::Compaction::Done { message, usage } => {
            // What the agent read is gone from its context too.
            state.files.forget(&session_id);
            state.db.add_session_usage(
                &session_id,
                usage.cost,
                usage.prompt_tokens,
                usage.completion_tokens,
                usage.cached_tokens,
            )?;
            Ok(CompactResult {
                message: *message,
                used_tokens: agent::stored_tokens(&state.db, &session_id)? as i64,
            })
        }
        agent::Compaction::Skipped => Err(AppError::msg("There is too little to compact yet.")),
        agent::Compaction::Failed(reason) => Err(AppError::msg(reason)),
    }
}

const HANDOVER_SYSTEM_PROMPT: &str = "You are pumr, a coding assistant. The current working session is being handed off to a fresh session. Write a self-contained handover briefing that lets the next assistant continue seamlessly. Cover, when relevant:\n- The user's overall goal and any constraints or decisions already made.\n- What has been completed so far, with concrete file paths and key changes.\n- The current state of the work: what works, what is untested, what is still in progress.\n- Important commands, findings, errors or gotchas discovered.\n- Open questions or decisions that still need the user.\n- Clear next steps.\nWrite it as a message from the user to the new assistant and begin by stating the goal. Use concise bullet points. Output only the briefing and do not call any tools.";

#[tauri::command]
pub async fn summarize_session(state: State<'_, AppState>, session_id: String) -> Result<String> {
    let settings = state.settings();

    let session = state.db.get_session(&session_id)?;
    let (earlier, recent) = handover_source(&state.db, &session_id)?;
    if handover_transcript(earlier.as_deref(), &recent, usize::MAX).is_empty() {
        return Err(AppError::msg("There is nothing to hand over yet."));
    }

    let model = settings
        .model
        .handover_model
        .clone()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            session
                .model
                .clone()
                .filter(|value| !value.trim().is_empty())
        })
        .or_else(|| settings.model.default_model.clone())
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| AppError::msg("No model configured. Pick a model before handing over."))?;
    state.load_catalog().await;
    let client = state.llm();
    client.keys.require(&model)?;

    let info = state
        .cached_models()
        .and_then(|models| models.into_iter().find(|entry| entry.id == model));
    // A session is handed over when it has grown long, so whole it is the
    // request the model rejects.
    let transcript = handover_transcript(
        earlier.as_deref(),
        &recent,
        handover_budget(info.as_ref().map_or(0, |entry| entry.context_length)),
    );
    let fallback_pricing = info.as_ref().map(|entry| {
        (
            entry.prompt_price_per_m / 1_000_000.0,
            entry.completion_price_per_m / 1_000_000.0,
        )
    });

    let registration = state.register_cancel(&format!("handover:{session_id}"));
    let mut summary = String::new();
    let result = client
        .stream_chat(
            &model,
            vec![
                ChatMessage::text("system", HANDOVER_SYSTEM_PROMPT),
                ChatMessage::text("user", format!("# Session transcript\n\n{transcript}")),
            ],
            None,
            None,
            fallback_pricing,
            &[],
            PromptCache::off(),
            registration.token(),
            &mut |chunk| {
                if let ChatChunk::Delta(text) = chunk {
                    summary.push_str(&text);
                }
            },
        )
        .await;
    drop(registration);
    result?;

    let summary = summary.trim().to_string();
    if summary.is_empty() {
        return Err(AppError::msg(
            "The model returned an empty handover summary.",
        ));
    }
    Ok(summary)
}

/// Transcript text a handover carries when the context length of its model is
/// not known.
const HANDOVER_DEFAULT_TRANSCRIPT_CHARS: usize = 400_000;

/// Transcript characters a handover may carry. As for a side question, at
/// about four characters a token this leaves half of the model's window to the
/// instructions and the briefing.
fn handover_budget(context_length: i64) -> usize {
    match usize::try_from(context_length) {
        Ok(tokens) if tokens > 0 => tokens.saturating_mul(2),
        _ => HANDOVER_DEFAULT_TRANSCRIPT_CHARS,
    }
}

/// What there is to hand over of a session: the summary of its latest
/// compaction checkpoint, if it has one, and the transcript of the messages
/// after it. That is where the model's own history of the session starts.
fn handover_source(db: &Db, session_id: &str) -> Result<(Option<String>, String)> {
    let checkpoint = db.latest_checkpoint(session_id)?;
    let after = checkpoint.as_ref().map_or(-1, |entry| entry.upto_seq);
    let recent = build_transcript(&db.list_messages_after(session_id, after)?);
    Ok((checkpoint.map(|entry| entry.summary), recent))
}

/// The transcript a handover is written from, within `max_chars`. The summary
/// of what was compacted stays whole; of the messages after it that do not fit
/// next to it, the latest are kept.
fn handover_transcript(earlier: Option<&str>, recent: &str, max_chars: usize) -> String {
    let Some(earlier) = earlier.map(str::trim).filter(|text| !text.is_empty()) else {
        return transcript_tail(recent, max_chars);
    };
    let summary = format!("## Summary of the earlier session\n{earlier}");
    let room = max_chars.saturating_sub(summary.chars().count());
    if recent.is_empty() || room == 0 {
        return summary;
    }
    format!("{summary}\n\n{}", transcript_tail(recent, room))
}

fn build_transcript(messages: &[Message]) -> String {
    const MAX_CONTENT: usize = 4000;
    const MAX_TOOL_OUTPUT: usize = 1500;
    const MAX_ARGUMENTS: usize = 300;

    let mut out = String::new();
    for message in messages {
        match message.role.as_str() {
            "user" => {
                out.push_str("\n## User\n");
                push_truncated(&mut out, &message.content, MAX_CONTENT);
                if !message.mentions.is_empty() {
                    let refs = message
                        .mentions
                        .iter()
                        .map(|mention| format!("{}:{}", mention.kind, mention.value))
                        .collect::<Vec<_>>()
                        .join(", ");
                    out.push_str(&format!("\n(references: {refs})"));
                }
            }
            "assistant" => {
                out.push_str("\n## Assistant\n");
                push_truncated(&mut out, &message.content, MAX_CONTENT);
                for call in &message.tool_calls {
                    out.push_str(&format!(
                        "\n- tool call {}({})\n",
                        call.name,
                        truncate(&call.arguments, MAX_ARGUMENTS)
                    ));
                }
            }
            "tool" => {
                out.push_str(&format!(
                    "\n### Tool result: {}\n",
                    message.tool_name.as_deref().unwrap_or("tool")
                ));
                push_truncated(&mut out, &message.content, MAX_TOOL_OUTPUT);
            }
            _ => {}
        }
    }
    out.trim().to_string()
}

fn push_truncated(out: &mut String, text: &str, max: usize) {
    if text.trim().is_empty() {
        return;
    }
    out.push_str(&truncate(text, max));
    out.push('\n');
}

fn truncate(text: &str, max: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max {
        return trimmed.to_string();
    }
    let head: String = trimmed.chars().take(max).collect();
    format!("{head}… [truncated]")
}

/// Transcript text a side question carries at most. Only the latest part of a
/// long session is sent, so asking stays cheap however long the session is.
const SIDE_QUESTION_MAX_TRANSCRIPT_CHARS: usize = 48_000;

const SIDE_QUESTION_SYSTEM_PROMPT: &str = "You are pumr, a coding assistant. The user asks a quick side question while working in a coding session. It may be about that session or have nothing to do with it. Answer directly and briefly, from the session transcript when one is given and from what you know otherwise. You have no tools here: you cannot read files, run commands or change anything, so never claim that you did, and say so when the transcript does not hold the answer. Your answer is shown next to the chat and is not added to the session, so the agent working there never sees it.";

/// Key under which the side question of `session_id` can be stopped with
/// `stop_generation`.
fn side_question_cancel_key(session_id: &str) -> String {
    format!("side-question:{session_id}")
}

/// Transcript characters a side question may carry: the cap, or less for a
/// model whose context would not hold that much. At about four characters a
/// token this leaves half of the window to the question and the answer.
fn side_question_budget(context_length: i64) -> usize {
    match usize::try_from(context_length) {
        Ok(tokens) if tokens > 0 => SIDE_QUESTION_MAX_TRANSCRIPT_CHARS.min(tokens.saturating_mul(2)),
        _ => SIDE_QUESTION_MAX_TRANSCRIPT_CHARS,
    }
}

/// The end of `transcript` within `max_chars`, starting at a message where one
/// begins in it, with a note that the beginning is missing.
fn transcript_tail(transcript: &str, max_chars: usize) -> String {
    let total = transcript.chars().count();
    if total <= max_chars {
        return transcript.to_string();
    }
    let start = transcript
        .char_indices()
        .nth(total - max_chars)
        .map_or(0, |(index, _)| index);
    let tail = &transcript[start..];
    let tail = tail.find("\n## ").map_or(tail, |index| &tail[index + 1..]);
    format!("[The beginning of the session is left out.]\n\n{tail}")
}

/// Answers a side question (`/btw` in the chat box) about the session or
/// anything else and streams the answer to `channel`. The model gets the end
/// of the transcript and no tools, and nothing is added to the session, so a
/// question can be asked while a turn runs. A newer question for the same
/// session replaces a running one; `stop_generation` with
/// [`side_question_cancel_key`] stops it.
#[tauri::command]
pub async fn ask_side_question(
    state: State<'_, AppState>,
    session_id: String,
    question: String,
    model: String,
    channel: Channel<SideAnswerEvent>,
) -> Result<SideAnswer> {
    let question = question.trim();
    if question.is_empty() {
        return Err(AppError::msg("Type a question after /btw."));
    }
    let model = model.trim().to_string();
    if model.is_empty() {
        return Err(AppError::msg(
            "No model configured. Pick a model before asking.",
        ));
    }
    // Registered before anything slow, so Stop reaches it from the start.
    let registration = state.register_cancel(&side_question_cancel_key(&session_id));
    let settings = state.settings();
    let session = state.db.get_session(&session_id)?;
    let messages = state.db.list_messages(&session_id)?;
    state.load_catalog().await;
    let client = state.llm();
    client.keys.require(&model)?;
    let info = state
        .cached_models()
        .and_then(|models| models.into_iter().find(|entry| entry.id == model));

    let mut system_prompt = SIDE_QUESTION_SYSTEM_PROMPT.to_string();
    if let Ok(root) = project_root(&state, &session.project_id) {
        system_prompt.push_str(&format!(
            "\n\nThe session works in the project folder {}.",
            root.display()
        ));
    }
    if let Some(language) = reply_language(&settings) {
        system_prompt.push_str(&format!("\n\nAlways respond in {}.", language));
    }
    let transcript = transcript_tail(
        &build_transcript(&messages),
        side_question_budget(info.as_ref().map_or(0, |entry| entry.context_length)),
    );
    let prompt = if transcript.is_empty() {
        question.to_string()
    } else {
        format!("# Session transcript\n\n{transcript}\n\n# Side question\n\n{question}")
    };

    let mut answer = String::new();
    let result = client
        .stream_chat(
            &model,
            vec![
                ChatMessage::text("system", system_prompt),
                ChatMessage::text("user", prompt),
            ],
            None,
            None,
            info.as_ref().map(|entry| {
                (
                    entry.prompt_price_per_m / 1_000_000.0,
                    entry.completion_price_per_m / 1_000_000.0,
                )
            }),
            &[],
            PromptCache::off(),
            registration.token(),
            &mut |chunk| {
                if let ChatChunk::Delta(text) = chunk {
                    answer.push_str(&text);
                    let _ = channel.send(SideAnswerEvent::Delta { text });
                }
            },
        )
        .await;
    drop(registration);
    let outcome = result?;

    // The session pays for what is asked in it.
    state.db.add_session_usage(
        &session_id,
        outcome.usage.cost,
        outcome.usage.prompt_tokens,
        outcome.usage.completion_tokens,
        outcome.usage.cached_tokens,
    )?;
    let answer = answer.trim().to_string();
    if answer.is_empty() && !outcome.cancelled {
        return Err(AppError::msg("The model returned an empty answer."));
    }
    Ok(SideAnswer {
        answer,
        cancelled: outcome.cancelled,
    })
}

/// The OS, app and webview versions for a chat's debug log.
#[tauri::command]
pub async fn get_system_info(app: AppHandle) -> Result<debug_log::SystemInfo> {
    let app_version = app.package_info().version.to_string();
    blocking(move || Ok(debug_log::system_info(app_version))).await
}

/// What decides the permission prompts of a chat beyond the saved settings,
/// for its debug log.
#[tauri::command]
pub fn get_permission_state(
    state: State<'_, AppState>,
    conversation_id: String,
    project_id: Option<String>,
) -> debug_log::PermissionState {
    permission_state(&state, &conversation_id, project_id.as_deref())
}

fn permission_state(
    state: &AppState,
    conversation_id: &str,
    project_id: Option<&str>,
) -> debug_log::PermissionState {
    let variables = project_id
        .and_then(|id| state.db.get_project(id).ok())
        .map(|project| state.permissions.project_environment(Path::new(&project.path)))
        .unwrap_or_default();
    let own = |name: &str| {
        variables
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    };
    let [session_folders, session_read_folders, chat_path_folders, chat_secret_folders] =
        state.permissions.unsaved_grants(conversation_id);
    debug_log::PermissionState {
        command_path: own("PATH").or_else(|| {
            crate::shell_env::command_var("PATH").and_then(|path| path.into_string().ok())
        }),
        login_shell: crate::shell_env::from_login_shell(),
        project_variables: variables.iter().map(|(name, _)| name.clone()).collect(),
        session_folders,
        session_read_folders,
        chat_path_folders,
        chat_secret_folders,
        chat_command_rules: state.permissions.session_command_rules(conversation_id),
    }
}

/// Asks `model` which parts of `text`, one excerpt of a chat's debug log, are
/// personal or secret, so the export can replace them with placeholders. The
/// user picks the model; `stop_generation` with
/// [`debug_log::ANONYMIZE_CANCEL_KEY`] cancels the request.
#[tauri::command]
pub async fn find_sensitive_data(
    state: State<'_, AppState>,
    model: String,
    text: String,
) -> Result<Vec<debug_log::SensitiveFinding>> {
    let model = model.trim().to_string();
    if model.is_empty() {
        return Err(AppError::msg("Pick a model to anonymize the log with."));
    }
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    state.load_catalog().await;
    let client = state.llm();
    client.keys.require(&model)?;

    let registration = state.register_cancel(debug_log::ANONYMIZE_CANCEL_KEY);
    let mut reply = String::new();
    let result = client
        .stream_chat(
            &model,
            vec![
                ChatMessage::text("system", debug_log::ANONYMIZE_SYSTEM_PROMPT),
                ChatMessage::text("user", format!("<log>\n{text}\n</log>")),
            ],
            None,
            None,
            None,
            &[],
            PromptCache::off(),
            registration.token(),
            &mut |chunk| {
                if let ChatChunk::Delta(delta) = chunk {
                    reply.push_str(&delta);
                }
            },
        )
        .await;
    drop(registration);
    if result?.cancelled {
        return Err(AppError::msg("Anonymization was cancelled."));
    }
    debug_log::parse_findings(&reply, &text).ok_or_else(|| {
        AppError::msg("The model did not answer with a list of findings. Try another model.")
    })
}

/// Saves a chat's debug log where the user picks in a native save dialog.
/// Writing only after the dialog keeps the webview from choosing a path.
/// `None` when the dialog is cancelled.
#[tauri::command]
pub async fn save_debug_log(
    app: AppHandle,
    title: String,
    file_name: String,
    content: String,
) -> Result<Option<String>> {
    // `blocking_save_file` waits for the dialog and must not run on the main
    // thread, which is where synchronous commands run.
    blocking(move || {
        let picked = app
            .dialog()
            .file()
            .set_title(title)
            .set_file_name(debug_log::log_file_name(&file_name))
            .add_filter("Markdown", &["md"])
            .blocking_save_file();
        let Some(file_path) = picked else {
            return Ok(None);
        };
        let path = file_path
            .into_path()
            .map_err(|error| AppError::msg(error.to_string()))?;
        std::fs::write(&path, content)?;
        Ok(Some(path.to_string_lossy().to_string()))
    })
    .await
}

fn truncate_title(content: &str) -> String {
    content
        .lines()
        .next()
        .unwrap_or(DEFAULT_SESSION_TITLE)
        .chars()
        .take(60)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_messages_lose_fences_and_quotes() {
        assert_eq!(
            clean_commit_message("```\nAdd login\n\nExplain why.\n```\n"),
            "Add login\n\nExplain why."
        );
        assert_eq!(clean_commit_message("\"Fix typo\"\n"), "Fix typo");
        assert_eq!(clean_commit_message("  \n "), "");
    }

    #[test]
    fn a_called_prompt_reaches_the_model_as_context_of_its_message() {
        let settings = Settings::default();

        let context = with_called_prompt(String::new(), &settings, Some("code-review"));
        assert!(context.starts_with("## Prompt: Code Review\n\nThe user called this prompt"));
        assert!(context.ends_with(config::default_code_review_prompt().trim()));

        let context = with_called_prompt("## File: a.rs".into(), &settings, Some("bugfixer"));
        assert!(context.starts_with("## File: a.rs\n\n## Prompt: Bugfix\n\n"));
    }

    #[test]
    fn a_message_without_a_known_or_written_prompt_keeps_its_context() {
        let mut settings = Settings::default();
        settings.prompts.user_system_prompts.push(config::UserSystemPrompt {
            id: "blank".to_string(),
            name: "Blank".to_string(),
            prompt: "  \n".to_string(),
        });
        for prompt_id in [None, Some("no-such-prompt"), Some("blank"), Some("")] {
            assert_eq!(
                with_called_prompt("ctx".into(), &settings, prompt_id),
                "ctx",
                "{prompt_id:?}"
            );
        }
    }

    #[test]
    fn side_question_keeps_a_short_transcript_whole() {
        let transcript = "## User\nhello\n\n## Assistant\nhi";
        assert_eq!(transcript_tail(transcript, 1000), transcript);
        assert_eq!(transcript_tail("", 1000), "");
    }

    #[test]
    fn side_question_sends_the_end_of_a_long_transcript() {
        let transcript = format!(
            "## User\n{}\n\n## Assistant\nfirst answer\n\n## User\nlatest question",
            "x".repeat(500)
        );
        // Thirty characters reach back into the middle of "first answer".
        let tail = transcript_tail(&transcript, 30);
        assert_eq!(
            tail,
            "[The beginning of the session is left out.]\n\n## User\nlatest question"
        );
    }

    #[test]
    fn side_question_tail_survives_multibyte_text_without_a_heading() {
        let tail = transcript_tail(&"ä".repeat(100), 10);
        assert!(tail.ends_with(&"ä".repeat(10)));
        assert!(!tail.ends_with(&"ä".repeat(11)));
    }

    #[test]
    fn side_question_budget_follows_small_context_windows() {
        assert_eq!(side_question_budget(0), SIDE_QUESTION_MAX_TRANSCRIPT_CHARS);
        assert_eq!(side_question_budget(-1), SIDE_QUESTION_MAX_TRANSCRIPT_CHARS);
        assert_eq!(side_question_budget(8_000), 16_000);
        assert_eq!(
            side_question_budget(200_000),
            SIDE_QUESTION_MAX_TRANSCRIPT_CHARS
        );
    }

    #[test]
    fn a_handover_of_a_long_session_carries_what_fits_the_model() {
        assert_eq!(handover_budget(0), HANDOVER_DEFAULT_TRANSCRIPT_CHARS);
        assert_eq!(handover_budget(-1), HANDOVER_DEFAULT_TRANSCRIPT_CHARS);
        assert_eq!(handover_budget(8_000), 16_000);
        assert_eq!(handover_budget(200_000), 400_000);

        let short = "## User\nhello\n\n## Assistant\nhi";
        assert_eq!(handover_transcript(None, short, 1_000), short);
        assert_eq!(handover_transcript(None, "", 1_000), "");

        // Each message is capped, but a long session has many of them.
        let turn = format!("## User\n{}\n\n## Assistant\ndone\n\n", "x".repeat(200));
        let long = format!("{}## User\nlatest request", turn.repeat(500));
        assert!(long.chars().count() > 100_000);
        let bounded = handover_transcript(None, &long, 2_000);
        assert!(bounded.chars().count() < 2_100, "{}", bounded.len());
        assert!(bounded.starts_with("[The beginning of the session is left out.]\n\n## "));
        assert!(bounded.ends_with("## User\nlatest request"));
    }

    #[test]
    fn a_handover_keeps_the_summary_of_a_compacted_session_whole() {
        let recent = "## User\nnext step\n\n## Assistant\ndone";
        assert_eq!(
            handover_transcript(Some("Goal: ship it.\n"), recent, 1_000),
            "## Summary of the earlier session\nGoal: ship it.\n\n## User\nnext step\n\n## Assistant\ndone"
        );
        assert_eq!(handover_transcript(Some(" \n"), recent, 1_000), recent);

        // The messages after the summary give way, oldest first.
        let long = format!("## User\n{}\n\n## Assistant\nlatest answer", "x".repeat(5_000));
        let bounded = handover_transcript(Some("Goal: ship it."), &long, 100);
        assert_eq!(
            bounded,
            "## Summary of the earlier session\nGoal: ship it.\n\n\
             [The beginning of the session is left out.]\n\n## Assistant\nlatest answer"
        );
        // Nothing came after it, or nothing fits next to it.
        let alone = "## Summary of the earlier session\nGoal: ship it.";
        assert_eq!(handover_transcript(Some("Goal: ship it."), "", 1_000), alone);
        assert_eq!(handover_transcript(Some("Goal: ship it."), &long, 10), alone);
    }

    #[test]
    fn a_compacted_session_is_handed_over_from_its_checkpoint() {
        let temp = tempfile::tempdir().unwrap();
        let state = app_state(temp.path());
        let project = state
            .db
            .upsert_project(&temp.path().display().to_string())
            .unwrap();
        let chat = state
            .db
            .create_session(&project.id, "chat", None, None, None, None, None)
            .unwrap();
        let say = |text: &str| {
            state
                .db
                .append_message(&chat.id, NewMessage::user(text, "", None, &[], &[]))
                .unwrap();
        };
        say("build the importer");
        say("now add tests");
        assert_eq!(
            handover_source(&state.db, &chat.id).unwrap(),
            (
                None,
                "## User\nbuild the importer\n\n## User\nnow add tests".to_string()
            )
        );

        // The first prompt is compacted away; the checkpoint itself is a
        // message too, and not one to hand over.
        state
            .db
            .append_checkpoint(&chat.id, "The importer is built.", 0, "model", (0.0, 0, 0, 0))
            .unwrap();
        say("ship it");
        let (earlier, recent) = handover_source(&state.db, &chat.id).unwrap();
        assert_eq!(earlier.as_deref(), Some("The importer is built."));
        assert_eq!(recent, "## User\nnow add tests\n\n## User\nship it");
    }

    #[test]
    fn global_rules_are_looked_up_in_the_home_folder_windows_names() {
        let files = |vars: Vec<(&'static str, &'static str)>| {
            home_rule_files(move |key| {
                vars.iter()
                    .find(|(name, _)| *name == key)
                    .map(|(_, value)| value.into())
            })
        };
        assert_eq!(
            files(vec![("HOME", "/home/ada")]),
            [
                PathBuf::from("/home/ada/.config/pumr/AGENTS.md"),
                PathBuf::from("/home/ada/.pumr/AGENTS.md"),
            ]
        );
        // Windows normally sets only this one.
        let windows = Path::new(r"C:\Users\ada");
        assert_eq!(
            files(vec![("USERPROFILE", r"C:\Users\ada")]),
            [
                windows.join(".config/pumr/AGENTS.md"),
                windows.join(".pumr/AGENTS.md"),
            ]
        );
        // As for the MCP and skill folders, `HOME` wins where both are set.
        assert_eq!(
            files(vec![("USERPROFILE", "/profile"), ("HOME", "/home/ada")])[1],
            PathBuf::from("/home/ada/.pumr/AGENTS.md")
        );
        assert!(files(vec![]).is_empty());
    }

    #[test]
    fn a_file_that_is_not_text_opens_as_binary_and_is_not_saved_over() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::write(root.join("notes.md"), "héllo\n").unwrap();
        // Latin-1: its é is a lone 0xE9, which no UTF-8 text contains.
        let latin1 = b"caf\xe9\n";
        std::fs::write(root.join("legacy.txt"), latin1).unwrap();

        let text = read_project_file(root, "notes.md").unwrap();
        assert_eq!((text.content.as_str(), text.binary), ("héllo\n", false));
        let binary = read_project_file(root, "legacy.txt").unwrap();
        assert_eq!((binary.content.as_str(), binary.binary), ("", true));
        assert_eq!(binary.path, "legacy.txt");

        // An editor that ignores the mark saves what it was given: nothing.
        let error = write_project_file(root, "legacy.txt", "").unwrap_err();
        assert!(error.to_string().contains("not text"), "{error}");
        assert_eq!(std::fs::read(root.join("legacy.txt")).unwrap(), latin1);

        write_project_file(root, "notes.md", "changed\n").unwrap();
        assert_eq!(
            read_project_file(root, "notes.md").unwrap().content,
            "changed\n"
        );
    }

    #[test]
    fn workspace_preserves_binary_files_even_when_the_bytes_are_valid_utf8() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let bytes = b"SQLite format 3\0\x01\x02";
        std::fs::write(root.join("data.db"), bytes).unwrap();

        let file = read_project_file(root, "data.db").unwrap();
        assert!(file.binary);
        assert!(file.content.is_empty());
        assert!(write_project_file(root, "data.db", "text").is_err());
        assert_eq!(std::fs::read(root.join("data.db")).unwrap(), bytes);
    }

    #[test]
    fn a_file_that_does_not_exist_yet_opens_empty_and_is_created_on_save() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();

        let missing = read_project_file(root, "src/new.rs").unwrap();
        assert_eq!((missing.content.as_str(), missing.binary), ("", false));
        write_project_file(root, "src/new.rs", "fn main() {}\n").unwrap();
        assert_eq!(
            read_project_file(root, "src/new.rs").unwrap().content,
            "fn main() {}\n"
        );

        // Whatever else keeps a file from being read is an error, not an
        // empty file to type into.
        assert!(read_project_file(root, "src").is_err());
        assert!(read_project_file(root, "../outside.txt").is_err());
        assert!(write_project_file(root, "../outside.txt", "x").is_err());
    }

    #[test]
    fn nested_rule_directories_list_the_most_specific_last() {
        let root = Path::new("/work/app");
        let directories = nested_rule_directories(
            root,
            &[
                "src/core/deep/file.rs",
                "src/lib.rs",
                "docs/guide.md",
                "README.md",
            ],
        );
        let relative: Vec<String> = directories
            .iter()
            .map(|directory| directory.strip_prefix(root).unwrap().display().to_string())
            .collect();
        assert_eq!(relative, ["docs", "src", "src/core", "src/core/deep"]);
    }

    #[test]
    fn plain_http_base_urls_are_limited_to_loopback() {
        for url in [
            "http://localhost:11434/v1",
            "http://127.0.0.1:8080",
            "http://127.0.0.2",
            "http://[::1]:1234/api",
            "https://openrouter.ai/api/v1",
            "",
        ] {
            assert_eq!(validate_base_url(url), Ok(()), "{url}");
        }
        for url in [
            "http://example.com",
            "http://10.0.0.1",
            "http://[::2]",
            "http://localhost.example.com",
            "ftp://localhost",
        ] {
            assert!(validate_base_url(url).is_err(), "{url}");
        }
    }

    #[test]
    fn saved_settings_keep_which_provider_keys_are_stored() {
        let entry = |base_url: &str, key_stored: bool| config::ProviderSettings {
            base_url: base_url.to_string(),
            enabled: None,
            key_stored,
        };
        let mut current = Settings::default();
        current
            .model
            .providers
            .insert("togetherai".into(), entry("", true));
        current
            .model
            .providers
            .insert("mistral".into(), entry("https://eu.example/v1", false));
        // Saved by a page that loaded its settings before the key changes.
        let mut incoming = Settings::default();
        incoming
            .model
            .providers
            .insert("mistral".into(), entry("https://eu.example/v1", true));
        incoming
            .model
            .providers
            .insert("groq".into(), entry("", false));

        keep_key_flags(&mut incoming, &current);
        drop_default_providers(&mut incoming);

        let providers = &incoming.model.providers;
        assert_eq!(providers["togetherai"], entry("", true));
        assert_eq!(providers["mistral"], entry("https://eu.example/v1", false));
        assert!(!providers.contains_key("groq"));
    }

    fn app_state(dir: &Path) -> AppState {
        let db = crate::db::Db::open(&dir.join("pumr.sqlite")).unwrap();
        db.migrate().unwrap();
        AppState::new(
            db,
            dir.to_path_buf(),
            dir.join("settings.json"),
            Settings::default(),
        )
    }

    /// A chat whose agent proposed `text` for the memory.
    fn suggested(state: &AppState, dir: &Path, text: &str) -> (String, i64) {
        let project = state.db.upsert_project(&dir.display().to_string()).unwrap();
        let chat = state
            .db
            .create_session(&project.id, "chat", None, None, None, None, None)
            .unwrap();
        let suggestion = state
            .db
            .add_memory_suggestion(&chat.id, &chat.id, text, false, None)
            .unwrap();
        (chat.id, suggestion.id)
    }

    #[test]
    fn saving_a_suggestion_stores_it_as_the_user_edited_it_and_only_once() {
        let temp = tempfile::tempdir().unwrap();
        let state = app_state(temp.path());
        let (chat, id) = suggested(&state, temp.path(), "Ask me for every finding.");

        let saved = answer_memory_suggestion(
            &state,
            &chat,
            id,
            "save",
            Some(" Ask me for every finding\nin a review. "),
        )
        .unwrap();
        let texts = |settings: &Settings| -> Vec<String> {
            settings
                .memory
                .memories
                .iter()
                .map(|entry| entry.text.clone())
                .collect()
        };
        assert_eq!(texts(&saved), ["Ask me for every finding in a review."]);
        // In the running app and in the file the next start reads.
        assert_eq!(texts(&state.settings()), texts(&saved));
        assert_eq!(
            texts(&config::load_settings(&state.settings_path)),
            texts(&saved)
        );
        // The card is gone and the ask is answered.
        assert!(state
            .db
            .get_session(&chat)
            .unwrap()
            .memory_suggestions
            .is_empty());
        assert_eq!(
            state.db.memory_asks().unwrap()[0].outcome,
            Some(crate::memory::Outcome::Saved)
        );

        // A second click on a card that was slow to go.
        let again = answer_memory_suggestion(&state, &chat, id, "save", Some("Something else."))
            .unwrap();
        assert_eq!(texts(&again), texts(&saved));
    }

    #[test]
    fn dont_ask_again_switches_the_suggestions_off_and_keeps_the_memory() {
        let temp = tempfile::tempdir().unwrap();
        let state = app_state(temp.path());
        let (chat, id) = suggested(&state, temp.path(), "Keep answers short.");

        assert!(answer_memory_suggestion(&state, &chat, id, "later", None).is_err());
        let settings = answer_memory_suggestion(&state, &chat, id, "disable", None).unwrap();
        assert!(!settings.memory.memory_suggestions);
        assert!(settings.memory.memory_enabled);
        assert!(settings.memory.memories.is_empty());
        assert!(!config::load_settings(&state.settings_path)
            .memory
            .memory_suggestions);
        assert_eq!(
            state.db.memory_asks().unwrap()[0].outcome,
            Some(crate::memory::Outcome::Disabled)
        );
    }

    #[test]
    fn declining_a_suggestion_keeps_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let state = app_state(temp.path());
        let (chat, id) = suggested(&state, temp.path(), "Keep answers short.");

        let settings = answer_memory_suggestion(&state, &chat, id, "decline", None).unwrap();
        assert!(settings.memory.memories.is_empty());
        assert!(settings.memory.memory_suggestions);
        assert!(state
            .db
            .get_session(&chat)
            .unwrap()
            .memory_suggestions
            .is_empty());
        assert_eq!(
            state.db.memory_asks().unwrap()[0].outcome,
            Some(crate::memory::Outcome::Declined)
        );
    }

    #[test]
    fn remembered_preferences_come_before_the_environment() {
        let temp = tempfile::tempdir().unwrap();
        let state = app_state(temp.path());
        let (chat, _) = suggested(&state, temp.path(), "unused");
        let session = state.db.get_session(&chat).unwrap();
        let mut settings = Settings::default();
        settings.memory.memories = vec![crate::memory::MemoryEntry {
            id: "a".to_string(),
            text: "Keep answers short.".to_string(),
        }];
        let prompt = |settings: &Settings, mode: &config::Mode| {
            build_system_prompt(
                settings,
                &session,
                mode,
                &McpManager::empty(),
                &[],
                &[],
                temp.path(),
                None,
                &crate::environment::ProjectFacts::default(),
                false,
            )
        };

        let mode = config::resolve_mode(&settings, None);
        assert!(mode.include_global_prompts);
        let text = prompt(&settings, &mode);
        let remembered = text.find("# Remembered preferences").unwrap();
        assert!(text[remembered..].contains("\n- Keep answers short."));
        assert!(remembered < text.find("# Environment").unwrap());

        // A mode without the global prompts is sent nothing it can do without.
        let bare = config::Mode {
            include_global_prompts: false,
            ..mode.clone()
        };
        assert!(!prompt(&settings, &bare).contains("# Remembered preferences"));
        // Switched off, the entries are kept and not sent.
        settings.memory.memory_enabled = false;
        assert!(!prompt(&settings, &mode).contains("# Remembered preferences"));
    }

    #[test]
    fn a_turn_that_is_cut_off_leaves_its_chat_interrupted() {
        let temp = tempfile::tempdir().unwrap();
        let state = app_state(temp.path());
        let project = state
            .db
            .upsert_project(&temp.path().display().to_string())
            .unwrap();
        let chat = state
            .db
            .create_session(&project.id, "chat", None, None, None, None, None)
            .unwrap();
        let interrupted = || state.db.get_session(&chat.id).unwrap().interrupted;

        // A turn that ends, however it ends, leaves nothing to continue.
        drop(RunningTurn::begin(state.db.clone(), &chat.id).unwrap());
        assert!(!interrupted());

        // The machine slept while the reply was on its way.
        let mut running = RunningTurn::begin(state.db.clone(), &chat.id).unwrap();
        running.interrupted = true;
        drop(running);
        assert!(interrupted());

        // Continuing settles it. This time the app closes mid-turn, so the
        // turn never ends, and the next start finds its mark.
        let running = RunningTurn::begin(state.db.clone(), &chat.id).unwrap();
        assert!(!interrupted());
        std::mem::forget(running);
        state.db.migrate().unwrap();
        assert!(interrupted());
    }

    #[test]
    fn reverting_is_refused_while_a_turn_runs() {
        let temp = tempfile::tempdir().unwrap();
        let state = app_state(temp.path());
        let project = state
            .db
            .upsert_project(&temp.path().display().to_string())
            .unwrap();
        let chat = state
            .db
            .create_session(&project.id, "chat", None, None, None, None, None)
            .unwrap();
        let subagent = state
            .db
            .create_sub_session(&project.id, &chat.id, "subagent", None, None, None, None)
            .unwrap();
        let prompt = state
            .db
            .append_message(&chat.id, NewMessage::user("hi", "", None, &[], &[]))
            .unwrap();
        let sink = || SwappableSink::new(Arc::new(|_| {}));

        // The chat's own turn, and one a subagent below it runs by itself.
        for session_id in [&chat.id, &subagent.id] {
            let turn = state.register_turn(session_id, sink());
            let error = revert_to_message_blocking(&state, &prompt.id, false).unwrap_err();
            assert!(error.to_string().contains("Stop the running turn"));
            drop(turn);
        }
        assert_eq!(state.db.list_messages(&chat.id).unwrap().len(), 1);

        let reverted = revert_to_message_blocking(&state, &prompt.id, false).unwrap();
        assert_eq!(reverted.prompt, "hi");
        assert!(state.db.list_messages(&chat.id).unwrap().is_empty());
    }

    #[test]
    fn reverting_is_refused_while_the_chat_is_being_compacted() {
        let temp = tempfile::tempdir().unwrap();
        let state = app_state(temp.path());
        let project = state
            .db
            .upsert_project(&temp.path().display().to_string())
            .unwrap();
        let session = |title: &str| {
            state
                .db
                .create_session(&project.id, title, None, None, None, None, None)
                .unwrap()
        };
        let (chat, other) = (session("chat"), session("other"));
        let subagent = state
            .db
            .create_sub_session(&project.id, &chat.id, "subagent", None, None, None, None)
            .unwrap();
        let prompt = state
            .db
            .append_message(&chat.id, NewMessage::user("hi", "", None, &[], &[]))
            .unwrap();

        // The summary being written covers messages the revert would remove:
        // the chat's own, or those of a subagent below it.
        for session_id in [&chat.id, &subagent.id] {
            let compaction = state.register_cancel(&compaction_cancel_key(session_id));
            let error = revert_to_message_blocking(&state, &prompt.id, false).unwrap_err();
            assert!(error.to_string().contains("compaction to finish"), "{error}");
            drop(compaction);
        }
        assert_eq!(state.db.list_messages(&chat.id).unwrap().len(), 1);

        // Another chat's compaction does not stand in the way.
        let _compaction = state.register_cancel(&compaction_cancel_key(&other.id));
        revert_to_message_blocking(&state, &prompt.id, false).unwrap();
        assert!(state.db.list_messages(&chat.id).unwrap().is_empty());
    }

    fn changed_paths(state: &AppState, session_id: &str) -> Vec<String> {
        let mut paths: Vec<String> = session_changes_resolved(state, session_id)
            .unwrap()
            .into_iter()
            .map(|change| change.path)
            .collect();
        paths.sort();
        paths
    }

    #[test]
    fn session_changes_follow_a_running_turn() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let project_dir = root.join("project");
        std::fs::create_dir_all(&project_dir).unwrap();
        std::fs::write(project_dir.join("kept.txt"), "kept\n").unwrap();
        let state = app_state(&root);
        let project = state
            .db
            .upsert_project(&project_dir.display().to_string())
            .unwrap();
        let chat = state
            .db
            .create_session(&project.id, "chat", None, None, None, None, None)
            .unwrap();
        let shadow = open_shadow(&state, &project.id).unwrap();
        let sink = || SwappableSink::new(Arc::new(|_| {}));
        let prompt = |text: &str| {
            let base = shadow.snapshot(text).unwrap();
            state
                .db
                .append_message(&chat.id, NewMessage::user(text, "", Some(&base), &[], &[]))
                .unwrap();
        };

        // First turn: the list is read twice while the agent keeps editing.
        prompt("first");
        let turn = state.register_turn(&chat.id, sink());
        std::fs::write(project_dir.join("one.txt"), "one\n").unwrap();
        assert_eq!(changed_paths(&state, &chat.id), ["one.txt"]);
        std::fs::write(project_dir.join("two.txt"), "two\n").unwrap();
        assert_eq!(changed_paths(&state, &chat.id), ["one.txt", "two.txt"]);
        drop(turn);

        // The turn is over and its record frozen, as `finalize_changes` does.
        let after = shadow.snapshot("change set").unwrap();
        let frozen = shadow
            .changes_between(
                &state.db.session_base_commit(&chat.id).unwrap().unwrap(),
                &after,
            )
            .unwrap();
        state
            .db
            .set_session_changes_record(&chat.id, &frozen, Some(&after))
            .unwrap();
        // Edits made outside of a turn are not the session's.
        std::fs::write(project_dir.join("manual.txt"), "manual\n").unwrap();
        assert_eq!(changed_paths(&state, &chat.id), ["one.txt", "two.txt"]);

        // Second turn: what it changes shows up on top of the frozen record.
        prompt("second");
        let turn = state.register_turn(&chat.id, sink());
        std::fs::write(project_dir.join("three.txt"), "three\n").unwrap();
        assert_eq!(
            changed_paths(&state, &chat.id),
            ["one.txt", "three.txt", "two.txt"]
        );
        drop(turn);
    }

    /// Assembles a turn of a new chat whose mode uses `servers` of `mcp_json`,
    /// all of them approved. Returns the turn's context, the number of MCP
    /// tools it got and what the chat was told about its MCP servers.
    #[cfg(unix)]
    async fn assemble_with_mcp(
        project_root: &Path,
        mcp_json: &str,
        servers: &[&str],
        cancel: tokio_util::sync::CancellationToken,
    ) -> (String, usize, Vec<String>) {
        let temp = tempfile::tempdir().unwrap();
        let state = app_state(temp.path());
        std::fs::write(temp.path().join("mcp.json"), mcp_json).unwrap();
        let mut settings = Settings::default();
        settings.integrations.mcp_auto_discovery = false;
        settings.integrations.mcp_folders = vec![temp.path().display().to_string()];
        let project = state
            .db
            .upsert_project(&project_root.display().to_string())
            .unwrap();
        let chat = state
            .db
            .create_session(&project.id, "chat", None, None, None, None, None)
            .unwrap();
        let mut mode = config::resolve_mode(&settings, None);
        mode.mcp_servers = servers.iter().map(|name| name.to_string()).collect();
        let folders = &settings.integrations.mcp_folders;
        for config in crate::discovery::discover_mcp_servers(folders, &[], &[], false, &[]) {
            state.mcp.approve(&chat.id, &config);
        }

        let told = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink: EventSink = {
            let told = told.clone();
            Arc::new(move |routed: RoutedEvent| {
                let line = match routed.event {
                    StreamEvent::McpStarting { server } => format!("starting {server}"),
                    StreamEvent::McpReady { issues } => format!("ready {issues:?}"),
                    other => format!("{other:?}"),
                };
                told.lock().unwrap().push(line);
            })
        };
        let shadow =
            Arc::new(ShadowRepo::open(&state.data_dir, &project.id, project_root).unwrap());
        let (context, manager) = assemble_turn_context(
            &state,
            &settings,
            &chat.id,
            project_root,
            shadow,
            &mode,
            &[],
            cancel,
            &sink,
            Arc::new(FileIgnoreConfig::from_settings(&settings)),
        )
        .await;
        let told = told.lock().unwrap().clone();
        (context, manager.tools().len(), told)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_mcp_server_that_cannot_start_is_reported_to_the_chat_and_the_model() {
        let project = tempfile::tempdir().unwrap();
        let (context, tools, told) = assemble_with_mcp(
            project.path(),
            r#"{"mcpServers":{"gone":{"command":"/bin/sh","args":["-c","sleep 0.2; echo 'env: node: No such file or directory' >&2; exit 127"]}}}"#,
            &["gone", "missing"],
            Default::default(),
        )
        .await;
        assert_eq!(tools, 0);
        let [starting, ready] = told.as_slice() else {
            panic!("{told:?}");
        };
        assert_eq!(starting, "starting gone");
        // Both problems reach the user, each with its reason.
        assert!(
            ready.starts_with("ready [\"No MCP server named 'missing'"),
            "{ready}"
        );
        assert!(
            ready.contains("'gone' stopped during initialize: exit status: 127"),
            "{ready}"
        );
        assert!(
            ready.contains("env: node: No such file or directory"),
            "{ready}"
        );
        assert!(context.contains("## MCP connection issues\n- No MCP server named 'missing'"));
        assert!(context.contains("- MCP server 'gone' stopped during initialize"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stop_ends_the_wait_for_an_mcp_server_and_stops_the_server() {
        let project = tempfile::tempdir().unwrap();
        // Never answers. It runs in the project, where it leaves its pid.
        let pid_file = project.path().join("pid");
        let cancel = tokio_util::sync::CancellationToken::new();
        let stop = {
            let (cancel, pid_file) = (cancel.clone(), pid_file.clone());
            tokio::spawn(async move {
                while !pid_file.exists() {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                cancel.cancel();
            })
        };
        let started = std::time::Instant::now();
        let (context, tools, told) = assemble_with_mcp(
            project.path(),
            r#"{"mcpServers":{"silent":{"command":"/bin/sh","args":["-c","echo $$ > pid; exec sleep 30"]}}}"#,
            &["silent"],
            cancel,
        )
        .await;
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
        stop.await.unwrap();
        assert_eq!(tools, 0);
        assert_eq!(told, ["starting silent", "ready []"]);
        assert!(!context.contains("MCP connection issues"), "{context}");

        let pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let mut running = true;
        for _ in 0..200 {
            // SAFETY: signal 0 only asks whether the process exists.
            running = unsafe { libc::kill(pid, 0) } == 0;
            if !running {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(!running, "the server outlived the stopped turn");
    }
}
