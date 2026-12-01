use clap::{Parser, ValueEnum};
use markkit_converter::{
    Failure, Result, artifacts::Artifacts, config::Settings, database::Queue, worker::Converter,
};
use std::sync::Arc;

#[derive(Parser)]
#[command(
    name = "markkit-converter",
    about = "Optional Rust document conversion API and durable workers"
)]
struct Cli {
    #[arg(value_enum)]
    role: Role,
    #[arg(long)]
    once: bool,
}
#[derive(Clone, ValueEnum)]
enum Role {
    Api,
    Cpu,
    Gpu,
    #[value(hide = true)]
    InternalHelper,
}

fn main() {
    let cli = Cli::parse();
    let result = if matches!(cli.role, Role::InternalHelper) {
        markkit_converter::helper::run()
    } else {
        match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime.block_on(run(cli)),
            Err(_) => Err(Failure("runtime_unavailable")),
        }
    };
    if let Err(code) = result {
        eprintln!("{code}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Result<()> {
    let settings = Settings::from_env()?;
    let database = std::env::var("CONVERTER_DATABASE_URL")
        .unwrap_or_else(|_| "sqlite://conversions.sqlite".into());
    if (database.starts_with("postgres") || std::env::var("CONVERTER_S3_BUCKET").is_ok())
        && settings.native_revision == "development"
    {
        return Err(Failure("native_revision_required"));
    }
    let queue = Queue::connect(&database).await?;
    let artifacts = match std::env::var("CONVERTER_S3_BUCKET") {
        Ok(bucket) => Artifacts::s3(
            &bucket,
            std::env::var("CONVERTER_S3_ENDPOINT").ok().as_deref(),
        )?,
        Err(_) => Artifacts::local(
            std::env::var("CONVERTER_STORAGE_ROOT").unwrap_or_else(|_| "artifacts".into()),
        )?,
    };
    let converter = Converter {
        queue,
        artifacts,
        settings: Arc::new(settings),
    };
    match cli.role {
        Role::Api => {
            let token = std::env::var("CONVERTER_TOKEN").unwrap_or_default();
            let router = markkit_converter::api::router(converter, &token)?;
            let port = std::env::var("PORT")
                .unwrap_or_else(|_| "8090".into())
                .parse::<u16>()
                .map_err(|_| Failure("invalid_port"))?;
            let listener = tokio::net::TcpListener::bind(("0.0.0.0", port))
                .await
                .map_err(|_| Failure("listener_unavailable"))?;
            axum::serve(listener, router)
                .with_graceful_shutdown(async {
                    let _ = tokio::signal::ctrl_c().await;
                })
                .await
                .map_err(|_| Failure("listener_unavailable"))
        }
        Role::Cpu | Role::Gpu => {
            let pool = if matches!(cli.role, Role::Cpu) {
                "cpu"
            } else {
                "gpu"
            };
            loop {
                let worked = converter.work_once(pool).await?;
                if cli.once {
                    return Ok(());
                }
                if !worked {
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
            }
        }
        Role::InternalHelper => unreachable!(),
    }
}
