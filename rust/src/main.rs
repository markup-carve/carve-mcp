use std::path::PathBuf;
use std::process::ExitCode;

use rmcp::ServiceExt;

mod ast_patch2;
mod blocks;
mod config;
mod engine2;
mod failure;
mod lint_summary;
mod markdown_source;
mod reference_graph;
mod resources;
mod reviewed_edit;
mod server;
mod splice;
mod transport;
mod tree_walk;
mod upgrade;
mod workspace;

const HELP: &str = "carve-mcp-rs - native MCP server for Carve\n\nUsage: carve-mcp-rs [--config FILE] [--root PATH ...] [--allow-write] [--tool-profile PROFILE]\n       carve-mcp-rs [--help | --version]\n\nProfiles: review, convert, structure, workspace, all (default).\nWith or without workspace roots, serves MCP over standard input and output. Workspace access is disabled unless a root is supplied or configured.";

fn main() -> ExitCode {
    match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(server::WORKER_STACK_BYTES)
        .build()
    {
        Ok(runtime) => runtime.block_on(run()),
        Err(error) => {
            eprintln!("carve-mcp-rs failed: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> ExitCode {
    let arguments = std::env::args().skip(1).collect::<Vec<_>>();
    match arguments.as_slice() {
        [argument] if matches!(argument.as_str(), "-h" | "--help") => {
            println!("{HELP}");
            ExitCode::SUCCESS
        }
        [argument] if matches!(argument.as_str(), "-V" | "--version") => {
            println!("carve-mcp-rs {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        _ => {
            let mut roots = Vec::new();
            let mut allow_write = false;
            let mut config_path = None;
            let mut tool_profile = server::ToolProfile::All;
            let mut index = 0;
            while index < arguments.len() {
                match arguments[index].as_str() {
                    "--allow-write" => allow_write = true,
                    "--tool-profile" => {
                        index += 1;
                        let Some(value) = arguments.get(index) else {
                            eprintln!("--tool-profile requires a profile name.\n\n{HELP}");
                            return ExitCode::from(2);
                        };
                        if value.starts_with("--") {
                            eprintln!("--tool-profile requires a profile name.\n\n{HELP}");
                            return ExitCode::from(2);
                        }
                        match server::ToolProfile::parse(value) {
                            Ok(value) => tool_profile = value,
                            Err(error) => {
                                eprintln!("{error}\n\n{HELP}");
                                return ExitCode::from(2);
                            }
                        }
                    }
                    value if value.starts_with("--tool-profile=") => {
                        match server::ToolProfile::parse(&value[15..]) {
                            Ok(value) => tool_profile = value,
                            Err(error) => {
                                eprintln!("{error}\n\n{HELP}");
                                return ExitCode::from(2);
                            }
                        }
                    }
                    "--config" => {
                        index += 1;
                        let Some(value) = arguments.get(index) else {
                            eprintln!("--config requires a JSON file path.\n\n{HELP}");
                            return ExitCode::from(2);
                        };
                        config_path = Some(PathBuf::from(value));
                    }
                    value if value.starts_with("--config=") => {
                        if value.len() == 9 {
                            eprintln!("--config requires a JSON file path.\n\n{HELP}");
                            return ExitCode::from(2);
                        }
                        config_path = Some(PathBuf::from(&value[9..]))
                    }
                    "--root" => {
                        index += 1;
                        let Some(value) = arguments.get(index) else {
                            eprintln!("--root requires an absolute path.\n\n{HELP}");
                            return ExitCode::from(2);
                        };
                        roots.push(PathBuf::from(value));
                    }
                    value if value.starts_with("--root=") => roots.push(PathBuf::from(&value[7..])),
                    _ => {
                        eprintln!(
                            "Unknown arguments or combination: {}\n\n{HELP}",
                            arguments.join(" ")
                        );
                        return ExitCode::from(2);
                    }
                }
                index += 1;
            }
            if roots.iter().any(|root| !root.is_absolute()) {
                eprintln!("Workspace roots must be absolute paths.");
                return ExitCode::from(2);
            }
            let mut review = workspace::ReviewConfiguration::default();
            if let Some(path) = config_path {
                match config::load(&path) {
                    Ok((configured_roots, configured_review)) => {
                        roots.splice(0..0, configured_roots);
                        review = configured_review;
                    }
                    Err(error) => {
                        eprintln!("{error}");
                        return ExitCode::from(2);
                    }
                }
            }
            if allow_write && roots.is_empty() {
                eprintln!("--allow-write requires at least one --root.");
                return ExitCode::from(2);
            }
            let workspace = if roots.is_empty() {
                None
            } else {
                match workspace::Workspace::new(&roots, allow_write, review) {
                    Ok(value) => Some(value),
                    Err(error) => {
                        eprintln!("{error}");
                        return ExitCode::from(2);
                    }
                }
            };
            match server::CarveServer::with_workspace_and_profile(workspace, tool_profile)
                .serve(transport::LineTransport::new(
                    tokio::io::stdin(),
                    tokio::io::stdout(),
                ))
                .await
            {
                Ok(service) => match service.waiting().await {
                    Ok(_) => ExitCode::SUCCESS,
                    Err(error) => {
                        eprintln!("carve-mcp-rs failed: {error}");
                        ExitCode::FAILURE
                    }
                },
                Err(error) => {
                    eprintln!("carve-mcp-rs failed: {error}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}
