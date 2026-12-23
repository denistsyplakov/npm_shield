use std::{process::ExitCode, sync::Arc};

use anyhow::{Context, Result};
use chrono::Utc;
use npm_shield::{
    config::Config,
    server::{App, router},
};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Ошибка: {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<()> {
    let config = Config::from_env()?;
    let app = App::new(&config, Arc::new(Utc::now))?;
    let listener = TcpListener::bind(config.listen)
        .await
        .with_context(|| format!("не удалось открыть адрес {}", config.listen))?;
    println!("Прокси запущен: http://{}/", listener.local_addr()?);
    axum::serve(listener, router(app)).await?;
    Ok(())
}
