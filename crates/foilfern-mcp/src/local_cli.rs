//! CLI execution of tools through the shared registry, with JSON-lines results.

mod patch;

use std::io::{Read, Write};

use base64::Engine;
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
        /// Save design_preview to a new trusted local file or load it for design_apply --save.
        #[arg(long, value_name = "FILE")]
        patch: Option<String>,
        /// Write the first PNG from design_preview, design_review or render to a new file.
        #[arg(long, value_name = "FILE")]
        png: Option<String>,
    },
    /// Execute a JSON array of {tool, arguments} calls in one session.
    Batch {
        /// JSON file (optionally prefixed with @), or - for stdin.
        file: String,
        /// Continue after failed calls; the final exit status still reports failure.
        #[arg(long)]
        continue_on_error: bool,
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

fn extract_png(response: &mut Value, path: &str) -> Result<(), String> {
    let blocks = response["content"]
        .as_array_mut()
        .ok_or("Missing MCP content")?;
    let index = blocks
        .iter()
        .position(|v| v["type"] == "image" && v["mimeType"] == "image/png")
        .ok_or("No PNG in the tool response")?;
    let data = blocks[index]["data"].as_str().ok_or("Missing PNG data")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|e| e.to_string())?;
    std::fs::File::create_new(path)
        .and_then(|mut file| file.write_all(&bytes))
        .map_err(|e| format!("cannot create PNG {path}: {e}"))?;
    blocks.remove(index);
    response["structuredContent"]["result"]["png_path"] = json!(path);
    Ok(())
}

pub async fn execute(server: FoilfernMcp, command: Command, save: bool) -> Result<bool, String> {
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
            return Ok(true);
        }
        Command::Guide { topic } => {
            let text = FoilfernMcp::guide(topic).ok_or_else(|| {
                format!("Unknown guide {topic:?}; choose schematic, rc-lowpass, board or esp32-c3-devboard.")
            })?;
            println!("{text}");
            return Ok(true);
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
                "design_preview" if !save => (),
                "design_apply" if save => (),
                _ => return Err("--patch requires call design_preview without --save or call design_apply with --save".into()),
            }
            Some(path.clone())
        }
        _ => None,
    };
    let png = match &command {
        Command::Call {
            tool,
            png: Some(path),
            ..
        } => {
            if !matches!(tool.as_str(), "design_preview" | "design_review" | "render") {
                return Err("--png requires call design_preview, design_review or render".into());
            }
            Some(path.clone())
        }
        _ => None,
    };
    // Parse the entire batch before executing its first operation.
    let (calls, continue_on_error) = tokio::task::spawn_blocking(move || prepare(command))
        .await
        .map_err(|e| e.to_string())??;
    let runner = LocalRunner::new(server);
    let result = async {
        let source = patch_file.as_ref().map(|_| patch::source(&runner)).transpose()?;
        let patch = patch_file.as_deref().zip(source);
        let mut history = Vec::new();
        let mut success = true;
        for (index, call) in calls.into_iter().enumerate() {
            let mut arguments = Value::Object(call.arguments);
            if let Some((path, expected)) = patch && call.tool == "design_apply" {
                if arguments != json!({}) {
                    return Err("Omit apply arguments when loading --patch.".into());
                }
                arguments = json!({"preview":patch::restore(&runner, path, expected)?});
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
            if let Some(path) = &png && response["isError"] != true {
                if call.tool == "design_review"
                    && response["structuredContent"]["result"]["pages"].as_array().is_some_and(|pages| pages.len() > 1)
                {
                    return Err("--png requires a single review page. Omit --png to keep every image inline.".into());
                }
                extract_png(&mut response, path)?;
            }
            if let Some((path, expected)) = patch && response["isError"] != true {
                if call.tool == "design_preview" {
                    patch::save(&runner, path, expected)?;
                }
                response["structuredContent"]["result"]["patch_path"] = json!(path);
            }
            emit(index, &call.tool, &response)?;
            let failed = response["isError"] == true;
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
        if let Some(project) = runner.state().project()
            && project.lock().has_unsaved_changes() {
            eprintln!("foilfern-mcp: project has unsaved changes; use project_save in the batch or --save to persist them.");
            // A successful ephemeral edit must not masquerade as a saved change.
            success = false;
        }
        Ok(success)
    }.await;
    runner.close().await?;
    result
}
