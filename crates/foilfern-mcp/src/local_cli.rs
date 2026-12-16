//! CLI execution of tools through the shared registry, with JSON-lines results.

mod patch;
mod png;

use std::io::{Read, Write};

use clap::Subcommand;
use foilfern_mcp::{FoilfernMcp, local::LocalRunner};
use serde::Deserialize;
use serde_json::{Map, Value, json};

#[derive(Debug, Clone, Subcommand)]
pub enum Command {
    /// Read the complete tool catalog, schemas and starting instructions.
    Tools {
        /// Restrict schema details to one exact tool name.
        name: Option<String>,
    },
    /// Read an embedded workflow or example: schematic, board, rc-lowpass, esp32-c3-devboard.
    Guide {
        #[arg(default_value = "schematic")]
        topic: String,
    },
    /// Call one tool. JSON can be inline, @file, or - for stdin.
    Call {
        tool: String,
        #[arg(default_value = "{}")]
        json: String,
        /// Store a design preview or checked routing trial, or replay it with the matching apply tool and --save.
        #[arg(long, value_name = "FILE")]
        patch: Option<String>,
        /// Write the first PNG from design_preview, design_review or render to a new file.
        #[arg(long, value_name = "FILE")]
        png: Option<String>,
        /// Write all PNGs in image order to a new directory, returning result.png_paths.
        #[arg(long, value_name = "DIR", conflicts_with = "png")]
        png_dir: Option<String>,
    },
    /// Execute a JSON array of {tool, arguments} calls in one session.
    Batch {
        /// JSON file (optionally prefixed with @), or - for stdin.
        file: String,
        /// Continue after failed calls; the final exit status still reports failure.
        #[arg(long)]
        continue_on_error: bool,
        /// Write PNGs to a new directory by call and image index, returning result.png_paths.
        #[arg(long, value_name = "DIR")]
        png_dir: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    tool: String,
    #[serde(default)]
    arguments: Map<String, Value>,
}

fn input(path: &str) -> Result<String, String> {
    if path == "-" {
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .map_err(|e| e.to_string())?;
        Ok(text)
    } else {
        std::fs::read_to_string(path).map_err(|e| format!("cannot read {path}: {e}"))
    }
}

fn prepare(command: Command) -> Result<(Vec<Call>, bool), String> {
    match command {
        Command::Tools { .. } | Command::Guide { .. } => {
            Err("Discovery commands do not execute tools.".into())
        }
        Command::Call { tool, json, .. } => {
            let text = if json == "-" {
                input("-")?
            } else if let Some(path) = json.strip_prefix('@') {
                input(path)?
            } else {
                json
            };
            let arguments =
                serde_json::from_str(&text).map_err(|e| format!("invalid arguments JSON: {e}"))?;
            Ok((vec![Call { tool, arguments }], false))
        }
        Command::Batch {
            file,
            continue_on_error,
            ..
        } => {
            let calls = serde_json::from_str(&input(file.strip_prefix('@').unwrap_or(&file))?)
                .map_err(|e| format!("invalid batch JSON: {e}"))?;
            Ok((calls, continue_on_error))
        }
    }
}

// A singleton {$ref: "0#/structuredContent/result/preview"} takes a value from
// an earlier response. Other objects retain their ordinary tool-argument meaning.
fn references(value: &mut Value, history: &[Value]) -> Result<(), String> {
    match value {
        Value::Object(object) if object.len() == 1 && object.contains_key("$ref") => {
            let reference = object["$ref"].as_str().ok_or("$ref must be a string")?;
            let (index, pointer) = reference
                .split_once('#')
                .ok_or("$ref must be INDEX#JSON_POINTER")?;
            let index: usize = index.parse().map_err(|_| "invalid $ref index")?;
            let selected = history
                .get(index)
                .and_then(|result| result.pointer(pointer))
                .ok_or_else(|| format!("unresolved prior result reference {reference:?}"))?;
            *value = selected.clone();
        }
        Value::Object(object) => {
            for value in object.values_mut() {
                references(value, history)?;
            }
        }
        Value::Array(values) => {
            for value in values {
                references(value, history)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn emit(index: usize, tool: &str, response: &Value) -> Result<(), String> {
    let stdout = std::io::stdout();
    let mut output = stdout.lock();
    serde_json::to_writer(
        &mut output,
        &json!({"index":index,"tool":tool,"response":response}),
    )
    .map_err(|e| e.to_string())?;
    output
        .write_all(b"\n")
        .and_then(|_| output.flush())
        .map_err(|e| e.to_string())
}

async fn invoke(runner: &LocalRunner, tool: &str, arguments: Map<String, Value>) -> Value {
    match runner.call(tool, arguments).await {
        Ok(response) => serde_json::to_value(response)
            .unwrap_or_else(|e| json!({"isError":true,"error":e.to_string()})),
        Err(error) => json!({"isError":true,"error":error}),
    }
}

/// Result of a local command, mapped to the process exit status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Every call succeeded and nothing is left unsaved (exit 0).
    Success,
    /// A call failed (exit 1).
    Failed,
    /// Every call succeeded but the project has unsaved changes, which are
    /// discarded when the process ends (exit 3).
    Unsaved,
}

pub async fn execute(server: FoilfernMcp, command: Command, save: bool) -> Result<Status, String> {
    match &command {
        Command::Tools { name } => {
            let mut tools = server.tool_definitions();
            tools.sort_by(|a, b| a.name.cmp(&b.name));
            if let Some(name) = name {
                tools.retain(|tool| tool.name.as_ref() == name);
                if tools.is_empty() {
                    return Err(format!("Unknown tool {name:?}; run foilfern-mcp tools."));
                }
            }
            let catalog = json!({
                "instructions": server.instructions(),
                "guides": ["schematic", "rc-lowpass", "board", "esp32-c3-devboard"],
                "tools": tools,
            });
            serde_json::to_writer_pretty(std::io::stdout().lock(), &catalog)
                .map_err(|error| error.to_string())?;
            println!();
            return Ok(Status::Success);
        }
        Command::Guide { topic } => {
            let text = FoilfernMcp::guide(topic).ok_or_else(|| {
                format!("Unknown guide {topic:?}; choose schematic, rc-lowpass, board or esp32-c3-devboard.")
            })?;
            println!("{text}");
            return Ok(Status::Success);
        }
        _ => {}
    }
    let patch_file = match &command {
        Command::Call {
            tool,
            patch: Some(path),
            ..
        } => {
            match tool.as_str() {
                "design_preview" | "routing_compare" | "routing_prepare" if !save => (),
                "design_apply" | "routing_apply" if save => (),
                _ => return Err("--patch requires design_preview, routing_compare or routing_prepare without --save, or the matching apply tool with --save".into()),
            }
            Some(path.clone())
        }
        _ => None,
    };
    let images = png::Output::from_command(&command)?;
    // Parse the entire batch before executing its first operation.
    let (calls, continue_on_error) = tokio::task::spawn_blocking(move || prepare(command))
        .await
        .map_err(|e| e.to_string())??;
    images.prepare(&calls)?;
    let runner = LocalRunner::new(server);
    let result = async {
        let source = patch_file.as_ref().map(|_| patch::source(&runner)).transpose()?;
        let patch = patch_file.as_deref().zip(source);
        let mut history = Vec::new();
        let mut success = true;
        for (index, call) in calls.into_iter().enumerate() {
            let mut arguments = Value::Object(call.arguments);
            if let Some((path, expected)) = patch && matches!(call.tool.as_str(),"design_apply"|"routing_apply") {
                if arguments != json!({}) {
                    return Err("Omit apply arguments when loading --patch.".into());
                }
                arguments = if call.tool == "routing_apply" {
                    json!({"candidate":patch::restore_routing(&runner,path,expected)?})
                } else {
                    json!({"preview":patch::restore(&runner, path, expected)?})
                };
            }
            let mut response = match references(&mut arguments, &history) {
                Ok(()) => {
                    // references only replaces nested values; the root started as an object.
                    let arguments = arguments.as_object().cloned()
                        .ok_or("tool arguments must resolve to an object")?;
                    invoke(&runner, &call.tool, arguments).await
                }
                Err(error) => json!({"isError":true,"error":{"message":error}}),
            };
            images.extract(index, &mut response)?;
            // Without a checked candidate there is no patch to write, but the
            // trial evidence is still printed so the search need not be rerun.
            let mut patch_missing = false;
            if let Some((path, expected)) = patch && response["isError"] != true {
                match call.tool.as_str(){
                    "design_preview" => {
                        patch::save(&runner,path,expected,None)?;
                        response["structuredContent"]["result"]["patch_path"] = json!(path);
                    }
                    "routing_prepare"|"routing_compare" => {
                        let field=if call.tool=="routing_compare" {"recommended"}else{"candidate"};
                        match response["structuredContent"]["result"][field].as_str().map(str::to_owned) {
                            Some(id) => {
                                patch::save(&runner,path,expected,Some(&id))?;
                                response["structuredContent"]["result"]["patch_path"] = json!(path);
                            }
                            None => {
                                const MISSING: &str = "No checked routing candidate to save, so no patch was written. The trial result above is complete; inspect it instead of rerunning the search.";
                                eprintln!("foilfern-mcp: {MISSING}");
                                let result = &mut response["structuredContent"]["result"];
                                result["patch_path"] = Value::Null;
                                result["patch_error"] = json!(MISSING);
                                patch_missing = true;
                            }
                        }
                    }
                    _=>{
                        response["structuredContent"]["result"]["patch_path"] = json!(path);
                    }
                }
            }
            emit(index, &call.tool, &response)?;
            let failed = response["isError"] == true || patch_missing;
            history.push(response);
            if failed {
                success = false;
                if !continue_on_error { break; }
            }
        }
        if save && success && runner.state().project().is_some() {
            let response = invoke(&runner, "project_save", Map::new()).await;
            emit(history.len(), "project_save", &response)?;
            success = response["isError"] != true;
        }
        if !success {
            return Ok(Status::Failed);
        }
        if let Some(project) = runner.state().project()
            && project.lock().has_unsaved_changes() {
            eprintln!("foilfern-mcp: every call succeeded, but the project has unsaved changes and they are discarded (exit status 3); use project_save in the batch or --save to persist them.");
            // A successful ephemeral edit must not masquerade as a saved change.
            return Ok(Status::Unsaved);
        }
        Ok(Status::Success)
    }.await;
    runner.close().await?;
    result
}
