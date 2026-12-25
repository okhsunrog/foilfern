//! The `foilfern-mcp` binary (see the crate documentation).

use std::process::ExitCode;

use clap::Parser;
use std::sync::Arc;

use foilfern_mcp::{McpState, Session, StandaloneHost, user_docs_cache};

mod local_cli;

const SCHEMATIC_HELP: &str = r#"Schematic quick start (existing sheet and library parts)
  For an IC and nearby parts, write design.json like this. Replace the UUID
  placeholders and use physical pad numbers as keys in connections.

  {"version":1,"schematic":"Main","auto_layout":true,"add_components":{
    "ic":{"designator":"U1","value":"IC","device":"<device UUID>",
      "library_component":"<component UUID>","position":{"x":50.8,"y":50.8},
      "connections":{"5":"VCC","8":"GND"}},
    "cap":{"designator":"C1","value":"100n","device":"<device UUID>",
      "library_component":"<component UUID>","connections":{"1":"VCC","2":"GND"}}
  }}

  Set only the IC position in mm. Auto layout creates nets, places support
  parts and wires local signals with separate labeled GND stubs.
  Use new output filenames outside the project. Set apply.json to {} and
  review.json to {"schematic":"Main"}.

  foilfern-mcp --project project call design_preview @design.json --patch layout.ffpatch --png draft.png

  Open draft.png directly in your image viewer. No image library is needed.
  Inspect response.structuredContent.result (verified_pins, layout_metrics).
  Apply only your own trusted patch, then check the reopened sheet and PNG.

  foilfern-mcp --project project call design_apply @apply.json --patch layout.ffpatch --save &&
  foilfern-mcp --project project call design_review @review.json --png saved.png

  Set routes.json to {"automatic":{}}. Check the recommended candidate,
  then apply its saved patch in a separate process without rerouting.
  foilfern-mcp --project project call routing_compare @routes.json --patch board.ffpatch
  foilfern-mcp --project project call routing_apply --patch board.ffpatch --save

  batch takes --patch too: without --save the batch's last design preview or
  routing candidate writes the file; with --save it is replayed into the
  batch's one design_apply or routing_apply call given {}.
  Previews and candidates otherwise end with the process.

  One process at a time can work on a project. Add --read-only to look at its
  last saved state meanwhile, for example with board_get, drc_run or render.

  Output is JSON Lines. Apply with --save prints TWO records (apply, save).
  Check both for response.isError. Review prints one record. Inspect its
  response.structuredContent.result for unsaved_changes, metrics, components,
  connectivity and erc. Compare the PNGs with cmp draft.png saved.png.
  Use --png-dir DIR on call or batch for all images in a new directory.
  Look up each image by its index in response.structuredContent.result.png_paths.
  More workflows: guide schematic. Full schema: tools design_preview.

Exit status of call and batch
  0  every call succeeded and nothing is left unsaved
  1  a call failed (see response.isError)
  3  every call succeeded, but project changes were not saved and are
     discarded; add project_save to the batch or pass --save"#;

/// Foilfern tool server and local calls for LibrePCB-compatible projects and libraries.
#[derive(Debug, Clone, Parser)]
#[command(name = "foilfern-mcp", version, about, after_long_help = SCHEMATIC_HELP)]
struct Args {
    /// Workspace directory to open (created if it does not exist).
    #[arg(long, global = true)]
    workspace: Option<String>,
    /// Project (*.lpp file or directory) to open at startup.
    #[arg(long, global = true)]
    project: Option<String>,
    /// Serve streamable HTTP on this address (e.g. 127.0.0.1:8080, path
    /// /mcp) instead of stdio (needs the cargo feature `http`).
    #[arg(long)]
    http: Option<std::net::SocketAddr>,
    /// Save the open project after successful local calls.
    #[arg(long, global = true)]
    save: bool,
    /// Look at the saved project while another process works on it. The
    /// workspace stays closed and nothing can be saved.
    #[arg(long, global = true, requires = "project", conflicts_with = "save")]
    read_only: bool,
    #[command(subcommand)]
    command: Option<local_cli::Command>,
}

fn setup(args: &Args) -> Result<Session, String> {
    let mut session = Session::new();
    session.docs_cache = user_docs_cache();
    if let Some(ws) = args.workspace.as_ref().filter(|_| !args.read_only) {
        session
            .open_workspace(ws, true)
            .map_err(|e| format!("cannot open workspace {ws}: {e}"))?;
    }
    if let Some(p) = &args.project {
        let open = if args.read_only {
            session.open_project_read_only(p)
        } else {
            session.open_project(p)
        }
        .map_err(|e| format!("cannot open project {p}: {e}"))?;
        if let Some(notice) = &open.history_notice {
            eprintln!("foilfern-mcp: {notice}");
        }
    }
    Ok(session)
}

#[tokio::main]
async fn main() -> ExitCode {
    // Logs go to stderr; stdout is the MCP transport.
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn"))
        .target(env_logger::Target::Stderr)
        .init();
    let args = Args::parse();
    let executes_tools = matches!(
        &args.command,
        Some(local_cli::Command::Call { .. } | local_cli::Command::Batch { .. })
    );
    if (args.command.is_some() && args.http.is_some()) || (args.save && !executes_tools) {
        eprintln!("foilfern-mcp: local commands cannot use --http; --save requires call or batch.");
        return ExitCode::FAILURE;
    }
    let session = match tokio::task::spawn_blocking({
        let args = args.clone();
        move || setup(&args).map(Session::into_slots)
    })
    .await
    {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            eprintln!("foilfern-mcp: {e}");
            return ExitCode::FAILURE;
        }
        Err(e) => {
            eprintln!("foilfern-mcp: {e}");
            return ExitCode::FAILURE;
        }
    };
    // The standalone binary is a host which allows everything.
    let state = McpState::from_slots(session, Arc::new(StandaloneHost));
    if let Some(command) = args.command {
        return match local_cli::execute(
            foilfern_mcp::FoilfernMcp::with_state(state),
            command,
            args.save,
        )
        .await
        {
            Ok(local_cli::Status::Success) => ExitCode::SUCCESS,
            Ok(local_cli::Status::Failed) => ExitCode::FAILURE,
            Ok(local_cli::Status::Unsaved) => ExitCode::from(3),
            Err(error) => {
                eprintln!("foilfern-mcp: {error}");
                ExitCode::FAILURE
            }
        };
    }
    let result = match args.http {
        Some(addr) => serve_http(state, addr).await,
        None => foilfern_mcp::transport::serve_stdio(state).await,
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("foilfern-mcp: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(feature = "http")]
async fn serve_http(state: McpState, addr: std::net::SocketAddr) -> Result<(), String> {
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| e.to_string())?;
    let local = listener.local_addr().map_err(|e| e.to_string())?;
    eprintln!("foilfern-mcp: serving streamable HTTP on http://{local}/mcp");
    let shutdown = tokio_util::sync::CancellationToken::new();
    tokio::spawn({
        let shutdown = shutdown.clone();
        async move {
            let _ = tokio::signal::ctrl_c().await;
            shutdown.cancel();
        }
    });
    foilfern_mcp::transport::serve_http(state, listener, shutdown)
        .await
        .map_err(|e| e.to_string())
}

#[cfg(not(feature = "http"))]
async fn serve_http(_state: McpState, _addr: std::net::SocketAddr) -> Result<(), String> {
    Err("this build has no HTTP transport (build with --features http)".to_owned())
}
