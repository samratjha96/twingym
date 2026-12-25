use anyhow::Result;
use clap::{Parser, Subcommand};
use std::sync::Arc;
use twin_github::GitHubTwin;
use twin_linear::LinearTwin;
use twin_slack::SlackTwin;
use twin_stripe::StripeTwin;
use twingym_core::{Twin, World, build_app_with_console};

#[derive(Parser)]
#[command(
    name = "twingym",
    version,
    about = "Open-source LocalStack for SaaS & Agent APIs"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Start the local TwinGym server
    Serve {
        #[arg(long, default_value = "127.0.0.1")]
        bind: String,
        #[arg(long, default_value_t = 5110)]
        port: u16,
        #[arg(long, env = "TWINGYM_ADMIN_TOKEN", hide_env_values = true)]
        admin_token: Option<String>,
        /// Seed one or more fixtures on startup as SERVICE:FIXTURE (repeatable)
        #[arg(long = "seed", value_name = "SERVICE:FIXTURE")]
        seeds: Vec<String>,
    },
    /// Run a command with HTTPS traffic to simulated vendor hosts intercepted locally
    Exec {
        #[arg(long, default_value = "http://127.0.0.1:5110")]
        twin_url: String,
        #[arg(last = true, required = true)]
        cmd: Vec<String>,
    },
    /// Start the local stdio MCP server for coding agents
    Mcp {
        #[arg(long, default_value = "http://127.0.0.1:5110")]
        twin_url: String,
        #[arg(long, env = "TWINGYM_ADMIN_TOKEN", hide_env_values = true)]
        admin_token: Option<String>,
    },
}

fn default_twins() -> Vec<Arc<dyn Twin>> {
    vec![
        Arc::new(StripeTwin),
        Arc::new(GitHubTwin),
        Arc::new(LinearTwin),
        Arc::new(SlackTwin),
    ]
}

#[tokio::main]
async fn main() -> Result<()> {
    // Logs go to stderr: stdout carries JSON-RPC for `twingym mcp`.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "twingym=info".into()),
        )
        .init();

    let cli = Cli::parse();
    match cli.command {
        Command::Serve {
            bind,
            port,
            admin_token,
            seeds,
        } => {
            let twins = default_twins();
            let world = Arc::new(World::new(&twins)?);
            for spec in &seeds {
                let Some((svc, fixture)) = spec.split_once(':') else {
                    anyhow::bail!("invalid --seed '{spec}': expected SERVICE:FIXTURE");
                };
                let Some(twin) = twins.iter().find(|t| t.name() == svc) else {
                    anyhow::bail!("unknown service '{svc}' in --seed '{spec}'");
                };
                world.seed_service(twin.as_ref(), fixture)?;
                tracing::info!("Seeded {svc}:{fixture}");
            }
            let ui_and_mcp = twingym_mcp::console_router().merge(twingym_mcp::mcp_http_router(
                format!("http://127.0.0.1:{port}"),
                admin_token.clone(),
            ));
            let app = build_app_with_console(world, twins, admin_token, Some(ui_and_mcp));
            let addr = format!("{bind}:{port}");
            let listener = tokio::net::TcpListener::bind(&addr).await?;
            tracing::info!("TwinGym listening on http://{addr}");
            axum::serve(listener, app).await?;
        }
        Command::Exec { twin_url, cmd } => {
            let twins = default_twins();
            let hosts: Vec<String> = twins
                .iter()
                .flat_map(|t| t.hosts().iter().map(|h| (*h).to_string()))
                .collect();
            let code = twingym_proxy::run_exec(&twin_url, &hosts, &cmd).await?;
            std::process::exit(code);
        }
        Command::Mcp {
            twin_url,
            admin_token,
        } => {
            twingym_mcp::run_stdio_mcp(&twin_url, admin_token).await?;
        }
    }
    Ok(())
}
