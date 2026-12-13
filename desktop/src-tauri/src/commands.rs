use std::{
    fs,
    future::Future,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use base64::{Engine, engine::general_purpose::STANDARD};
use proof_core::BrowserArtifact;
use proof_engine::{
    planner::{Context, Criterion, DraftPlan, Mode, Requirements, Unverified, provider},
    sandbox,
    store::Store,
    workflow::{self, Progress, ProgressSink},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager, State, ipc::Channel};
use tauri_plugin_dialog::DialogExt;
use tokio::sync::oneshot;

type Reply<T> = Result<T, String>;

fn message(error: impl std::fmt::Display) -> String {
    error.to_string()
}

#[derive(Clone, Serialize)]
struct Project {
    path: PathBuf,
    name: String,
    metadata: Context,
}

#[derive(Default, Clone)]
struct Desktop {
    project: Arc<Mutex<Option<Project>>>,
    active: Arc<Mutex<Option<ActiveRun>>>,
    quitting: Arc<AtomicBool>,
}

struct ActiveRun {
    cancel: Option<oneshot::Sender<()>>,
}

impl Desktop {
    fn selection(&self) -> Reply<Project> {
        self.project
            .lock()
            .map_err(message)?
            .clone()
            .ok_or_else(|| "Choose a Git repository first".into())
    }

    fn check_project(&self, draft: &DraftPlan) -> Reply<()> {
        if draft.repository.as_ref() != Some(&self.selection()?.path) {
            return Err("The plan must use the repository selected in Proof".into());
        }
        Ok(())
    }

    fn cancel(&self) -> Reply<bool> {
        let mut active = self.active.lock().map_err(message)?;
        if let Some(run) = active.as_mut() {
            if let Some(cancel) = run.cancel.take() {
                let _ = cancel.send(());
            }
            return Ok(true);
        }
        Ok(false)
    }
}

async fn open_store() -> Reply<Store> {
    Store::open(&Store::default_directory().map_err(message)?, &[])
        .await
        .map_err(message)
}

fn block_on<T>(future: impl Future<Output = Reply<T>>) -> Reply<T> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(message)?
        .block_on(future)
}

async fn with_store<T, F, Work>(operation: F) -> Reply<T>
where
    T: Send + 'static,
    F: FnOnce(Store) -> Work + Send + 'static,
    Work: Future<Output = Reply<T>>,
{
    tauri::async_runtime::spawn_blocking(move || {
        block_on(async { operation(open_store().await?).await })
    })
    .await
    .map_err(message)?
}

#[tauri::command]
async fn pick_project(app: AppHandle, state: State<'_, Desktop>) -> Reply<Option<Project>> {
    let Some(chosen) = app
        .dialog()
        .file()
        .set_title("Select a Git repository")
        .blocking_pick_folder()
    else {
        return Ok(None);
    };
    let chosen = chosen.into_path().map_err(message)?;
    let (path, metadata) = Context::inspect(&chosen).map_err(message)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("Repository")
        .to_owned();
    let project = Project {
        path,
        name,
        metadata,
    };
    *state.project.lock().map_err(message)? = Some(project.clone());
    Ok(Some(project))
}

fn validate_spec(spec: &str) -> Reply<()> {
    if spec.trim().is_empty() || spec.len() > 32 * 1024 || spec.contains('\0') {
        return Err("Enter a UTF-8 specification of up to 32 KiB".into());
    }
    Ok(())
}

#[tauri::command]
fn criteria_from_spec(spec: String) -> Reply<Requirements> {
    validate_spec(&spec)?;
    let criteria: Vec<_> = spec
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            ["- [ ] ", "- [x] ", "- ", "* "]
                .iter()
                .find_map(|prefix| line.strip_prefix(prefix))
                .unwrap_or(line)
                .trim()
        })
        .filter(|line| !line.is_empty())
        .enumerate()
        .map(|(index, line)| Criterion {
            id: format!("R{}", index + 1),
            statement: line.into(),
            source_text: line.into(),
            required: true,
            ambiguity: None,
        })
        .collect();
    let requirements = Requirements { criteria };
    requirements.validate(Some(&spec)).map_err(message)?;
    Ok(requirements)
}

#[tauri::command]
fn extraction_preview(spec: String) -> Reply<provider::Preview> {
    validate_spec(&spec)?;
    provider::extraction_preview(&spec).map_err(message)
}

#[tauri::command]
async fn extract_requirements(spec: String, digest: String) -> Reply<Requirements> {
    validate_spec(&spec)?;
    provider::extract(&spec, &digest).await.map_err(message)
}

#[tauri::command]
async fn approve_requirements(requirements: Requirements) -> Reply<String> {
    with_store(move |store| async move {
        store
            .approve_requirements(&requirements)
            .await
            .map_err(message)
    })
    .await
}

#[tauri::command]
async fn plan_template(
    state: State<'_, Desktop>,
    requirements: Requirements,
    mode: Mode,
) -> Reply<DraftPlan> {
    let project = state.selection()?;
    let copy = requirements.clone();
    with_store(move |store| async move {
        store
            .authorize_requirements(copy)
            .await
            .map(|_| ())
            .map_err(message)
    })
    .await?;
    let unverified = requirements
        .criteria
        .iter()
        .map(|criterion| Unverified {
            criterion_id: criterion.id.clone(),
            reason: criterion
                .ambiguity
                .clone()
                .unwrap_or_else(|| "Choose an independent check for this criterion".into()),
        })
        .collect();
    Ok(DraftPlan {
        schema_version: 1,
        provider_request_sha256: None,
        mode,
        repository: Some(project.path),
        context: Some(project.metadata),
        server: None,
        requirements,
        checks: Vec::new(),
        unverified,
    })
}

#[tauri::command]
fn plan_preview(
    state: State<'_, Desktop>,
    requirements: Requirements,
    mode: Mode,
) -> Reply<provider::Preview> {
    let project = state.selection()?;
    provider::planning_preview(&requirements, Some(&project.metadata), mode).map_err(message)
}

#[tauri::command]
async fn draft_plan(
    state: State<'_, Desktop>,
    requirements: Requirements,
    mode: Mode,
    digest: String,
) -> Reply<DraftPlan> {
    let project = state.selection()?;
    let requirements = with_store(move |store| async move {
        store
            .authorize_requirements(requirements)
            .await
            .map_err(message)
    })
    .await?;
    provider::draft(
        requirements,
        Some((project.path, project.metadata)),
        mode,
        &digest,
    )
    .await
    .map_err(message)
}

#[tauri::command]
async fn approve_plan(state: State<'_, Desktop>, draft: DraftPlan, fetch: bool) -> Reply<String> {
    state.check_project(&draft)?;
    with_store(move |store| async move { store.approve_plan(&draft, fetch).await.map_err(message) })
        .await
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Demo,
    Plan { draft: Box<DraftPlan>, fetch: bool },
    Rerun { run_id: i64 },
}

#[derive(Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum RunUpdate {
    Progress { event: Value },
    Finished { report: Value },
    Error { message: String },
}

#[tauri::command]
fn start_run(
    app: AppHandle,
    state: State<'_, Desktop>,
    request: Request,
    updates: Channel<RunUpdate>,
) -> Reply<()> {
    if let Request::Plan { draft, .. } = &request {
        state.check_project(draft)?;
    }
    let (cancel, receiver) = oneshot::channel();
    {
        let mut active = state.active.lock().map_err(message)?;
        if active.is_some() {
            return Err("A verification run is already active".into());
        }
        *active = Some(ActiveRun {
            cancel: Some(cancel),
        });
    }
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let result = block_on(execute(request, updates.clone(), receiver));
        if let Ok(mut active) = state.active.lock() {
            *active = None;
        }
        let event = match result {
            Ok(report) => RunUpdate::Finished { report },
            Err(message) => RunUpdate::Error { message },
        };
        let _ = updates.send(event);
        if state.quitting.load(Ordering::Relaxed) {
            app.exit(0);
        }
    });
    Ok(())
}

async fn execute(
    request: Request,
    updates: Channel<RunUpdate>,
    receiver: oneshot::Receiver<()>,
) -> Reply<Value> {
    let store = open_store().await?;
    let sink: ProgressSink = Arc::new(move |event: Progress| {
        if let Ok(event) = serde_json::to_value(event) {
            let _ = updates.send(RunUpdate::Progress { event });
        }
    });
    let cancellation = async {
        let _ = receiver.await;
    };
    let (report, _) = match request {
        Request::Demo => workflow::demo(&store, Some(sink), cancellation).await,
        Request::Plan { draft, fetch } => {
            let approved = store.authorize_plan(*draft, fetch).await.map_err(message)?;
            workflow::run_plan(&store, &approved, Some(sink), cancellation).await
        }
        Request::Rerun { run_id } => {
            workflow::rerun(&store, run_id, Some(sink), cancellation).await
        }
    }
    .map_err(message)?;
    Ok(report)
}

#[tauri::command]
fn cancel_run(state: State<'_, Desktop>) -> Reply<bool> {
    state.cancel()
}

#[tauri::command]
async fn history() -> Reply<Vec<Value>> {
    with_store(|store| async move { store.history(100).await.map_err(message) }).await
}

#[tauri::command]
async fn report(run_id: i64) -> Reply<Value> {
    with_store(move |store| async move {
        store
            .report(run_id)
            .await
            .map(|(report, _)| report)
            .map_err(message)
    })
    .await
}

#[tauri::command]
async fn screenshot(run_id: i64, digest: String) -> Reply<String> {
    let data = with_store(move |store| async move {
        store
            .visual_artifact(run_id, &digest, BrowserArtifact::Screenshot)
            .await
            .map_err(message)
    })
    .await?;
    Ok(STANDARD.encode(data))
}

#[tauri::command]
async fn export_report(app: AppHandle, run_id: i64) -> Reply<bool> {
    let document = report(run_id).await?;
    save(
        &app,
        &format!("proof-run-{run_id}.json"),
        "JSON report",
        "json",
        &serde_json::to_vec_pretty(&document).map_err(message)?,
    )
}

#[tauri::command]
async fn export_trace(app: AppHandle, run_id: i64, digest: String) -> Reply<bool> {
    let data = with_store(move |store| async move {
        store
            .visual_artifact(run_id, &digest, BrowserArtifact::Trace)
            .await
            .map_err(message)
    })
    .await?;
    save(
        &app,
        &format!("proof-trace-{run_id}.zip"),
        "Playwright trace",
        "zip",
        &data,
    )
}

fn save(app: &AppHandle, name: &str, label: &str, extension: &str, data: &[u8]) -> Reply<bool> {
    let Some(path) = app
        .dialog()
        .file()
        .set_file_name(name)
        .add_filter(label, &[extension])
        .blocking_save_file()
    else {
        return Ok(false);
    };
    fs::write(path.into_path().map_err(message)?, data).map_err(message)?;
    Ok(true)
}

#[tauri::command]
async fn settings() -> Value {
    json!({"provider_configured": provider::key_configured(), "docker": sandbox::desktop_status().await,
        "store_directory": Store::default_directory().ok()})
}

#[tauri::command]
fn save_provider_key(key: String) -> Reply<()> {
    provider::set_key(&key).map_err(message)
}

#[tauri::command]
async fn prepare_docker() -> Reply<sandbox::DesktopStatus> {
    sandbox::prepare_desktop_images().await
}

pub fn app() {
    tauri::Builder::default()
        .manage(Desktop::default())
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            pick_project,
            criteria_from_spec,
            extraction_preview,
            extract_requirements,
            approve_requirements,
            plan_template,
            plan_preview,
            draft_plan,
            approve_plan,
            start_run,
            cancel_run,
            history,
            report,
            screenshot,
            export_report,
            export_trace,
            settings,
            save_provider_key,
            prepare_docker
        ])
        .build(tauri::generate_context!())
        .expect("build Proof desktop")
        .run(|app, event| {
            if let tauri::RunEvent::ExitRequested { api, .. } = event {
                let state = app.state::<Desktop>();
                state.quitting.store(true, Ordering::Relaxed);
                if state.cancel().unwrap_or(false) {
                    api.prevent_exit();
                }
            }
        });
}
