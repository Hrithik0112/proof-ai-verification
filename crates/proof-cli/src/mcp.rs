use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use proof_engine::{
    planner::{self, ApprovedPlan},
    store::Store,
    workflow,
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    handler::server::{tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, Implementation, ServerCapabilities, ServerConfig},
    schemars,
    service::RequestContext,
    tool, tool_handler, tool_router,
};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::run_history::{Persistence, verified_report};

#[derive(Clone)]
struct VerificationServer {
    store: Arc<Store>,
    approved: Arc<BTreeMap<String, Arc<ApprovedPlan>>>,
    active_run: Arc<Mutex<()>>,
    shutdown: CancellationToken,
    tool_router: ToolRouter<Self>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct TaskId {
    #[schemars(length(equal = 64))]
    task_id: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RunId {
    #[schemars(range(min = 1))]
    run_id: i64,
}

#[tool_router]
impl VerificationServer {
    #[tool(
        description = "List verification tasks explicitly configured and approved by the operator.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    fn list_tasks(&self) -> CallToolResult {
        let tasks: Vec<_> = self
            .approved
            .iter()
            .map(|(digest, plan)| {
                json!({
                    "task_id": digest,
                    "check_count": plan.draft().checks.len(),
                    "fetch_dependencies": plan.fetch_dependencies()
                })
            })
            .collect();
        CallToolResult::structured(json!({"tasks": tasks}))
    }

    #[tool(
        description = "Run one configured task against committed source. Returns its stored verification report.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn run_approved_plan(
        &self,
        Parameters(TaskId { task_id }): Parameters<TaskId>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let plan = self
            .approved
            .get(&task_id)
            .cloned()
            .ok_or_else(|| ErrorData::invalid_params("unknown approved task ID", None))?;
        let lock =
            self.active_run.clone().try_lock_owned().map_err(|_| {
                ErrorData::internal_error("a verification run is already active", None)
            })?;
        let store = self.store.clone();
        let shutdown = self.shutdown.clone();
        let runtime = tokio::runtime::Handle::current();
        // The engine uses a thread-local cancellation future during sandbox execution.
        tokio::task::spawn_blocking(move || {
            let _lock = lock;
            runtime.block_on(async {
                if shutdown.is_cancelled() || context.ct.is_cancelled() {
                    return Err(ErrorData::internal_error("verification cancelled", None));
                }
                let (result, _) = workflow::run_plan(&store, &plan, None, async {
                    tokio::select! {
                        _ = shutdown.cancelled() => (),
                        _ = context.ct.cancelled() => (),
                    }
                })
                .await
                .map_err(tool_error)?;
                let (report, _) = verified_report(&store, &result).await.map_err(tool_error)?;
                Ok(CallToolResult::structured(report))
            })
        })
        .await
        .map_err(tool_error)?
    }

    #[tool(
        description = "Retrieve a stored report and verify its evidence by numeric run ID.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_report(
        &self,
        Parameters(RunId { run_id }): Parameters<RunId>,
    ) -> Result<CallToolResult, ErrorData> {
        if run_id < 1 {
            return Err(ErrorData::invalid_params("run ID must be positive", None));
        }
        let (report, _) = self.store.report(run_id).await.map_err(tool_error)?;
        Ok(CallToolResult::structured(report))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for VerificationServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("proof", env!("CARGO_PKG_VERSION")))
    }
}

pub(crate) async fn serve(
    persistence: &Persistence,
    plans: &[PathBuf],
    fetch: bool,
) -> Result<u8, Box<dyn std::error::Error>> {
    let store = Arc::new(persistence.open().await?);
    let mut approved = BTreeMap::new();
    for path in plans {
        let plan = store
            .authorize_plan(planner::read_document(path)?, fetch)
            .await?;
        approved.insert(plan.sha256().to_owned(), Arc::new(plan));
    }
    let shutdown = CancellationToken::new();
    let active_run = Arc::new(Mutex::new(()));
    let server = VerificationServer {
        store,
        approved: Arc::new(approved),
        active_run: active_run.clone(),
        shutdown: shutdown.clone(),
        tool_router: VerificationServer::tool_router(),
    };
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let completion = tokio::select! {
        result = async { server.serve(rmcp::transport::stdio_pipes()).await?.waiting().await?; Ok::<_, Box<dyn std::error::Error>>(0) } => result,
        _ = interrupt.recv() => Ok(130),
        _ = terminate.recv() => Ok(143),
    };
    shutdown.cancel();
    let _cleanup = active_run.lock().await;
    completion
}

fn tool_error(error: impl std::fmt::Display) -> ErrorData {
    eprintln!("proof mcp: {error}");
    ErrorData::internal_error(
        "verification request could not be completed; see server stderr",
        None,
    )
}
