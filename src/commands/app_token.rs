use clap::{Parser, Subcommand};
use rustical_store::auth::AuthenticationProvider;

#[derive(Debug, Parser)]
pub struct CreateArgs {
    principal: String,
    #[arg(long, help = "The app name")]
    name: String,
}

#[derive(Debug, Parser)]
pub struct RemoveArgs {
    principal: String,
    id: String,
}

#[derive(Debug, Parser)]
pub struct ListArgs {
    principal: String,
}

#[derive(Debug, Subcommand)]
pub enum AppTokenCommand {
    Create(CreateArgs),
    Remove(RemoveArgs),
    List(ListArgs),
}

#[derive(Parser, Debug)]
pub struct AppTokenArgs {
    #[command(subcommand)]
    pub command: AppTokenCommand,
}

#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub async fn cmd_app_token(
    user_store: &impl AuthenticationProvider,
    AppTokenArgs { command }: AppTokenArgs,
) -> anyhow::Result<()> {
    let principal = match &command {
        AppTokenCommand::Create(CreateArgs { principal, .. })
        | AppTokenCommand::Remove(RemoveArgs { principal, .. })
        | AppTokenCommand::List(ListArgs { principal }) => principal,
    };

    match &command {
        AppTokenCommand::Create(CreateArgs { name, .. }) => {
            let (_id, token) = user_store.create_app_token(principal, name.clone()).await?;
            println!("{}", token.into_inner());
        }
        AppTokenCommand::Remove(RemoveArgs { id, .. }) => {
            user_store.remove_app_token(principal, id).await?;
        }
        AppTokenCommand::List(ListArgs { .. }) => {
            println!(
                "{}",
                user_store
                    .get_app_tokens(principal)
                    .await?
                    .iter()
                    .map(|token| format!("{} - {}", token.id, token.name))
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }
    }
    Ok(())
}
