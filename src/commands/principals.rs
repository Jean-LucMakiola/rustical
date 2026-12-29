use std::io::IsTerminal;

use super::membership::MembershipArgs;
use crate::{
    app_token::{AppTokenArgs, cmd_app_token},
    commands::move_principals::{MoveArgs, cmd_move},
    config::Config,
    get_data_stores,
    membership::cmd_membership,
};
use anyhow::anyhow;
use argon2::password_hash::PasswordHasher;
use clap::{Parser, Subcommand};
use password_hash::phc::SaltString;
use rustical_store::{
    Secret, ShareStore,
    auth::{AuthenticationProvider, Principal, PrincipalType},
};

fn prompt_password_or_read_stdio() -> anyhow::Result<String> {
    let stdin = std::io::stdin();
    let password = if stdin.is_terminal() {
        rpassword::prompt_password_with_config(
            "Type in a password: ",
            rpassword::ConfigBuilder::new()
                .password_feedback_mask('*')
                .build(),
        )?
    } else {
        let mut password = String::new();
        let _ = stdin.read_line(&mut password)?;
        password.trim_end().to_string()
    };

    if password.is_empty() {
        return Err(anyhow!("Password is empty"));
    }

    Ok(password)
}

#[derive(Parser, Debug)]
pub struct PrincipalsArgs {
    #[command(subcommand)]
    pub command: PrincipalsCommand,
}

#[derive(Parser, Debug)]
pub struct CreateArgs {
    pub id: String,
    #[arg(value_enum, short, long)]
    pub principal_type: Option<PrincipalType>,
    #[arg(short, long)]
    pub name: Option<String>,
    // This argument is just there so that we can create a user password in an integration test
    // environment
    #[arg(long, hide = true)]
    pub for_testing_password_from_arg: Option<String>,
    #[arg(long, help = "Ask for password input")]
    pub password: bool,
    #[arg(long, help = "Overwrite existing principal")]
    pub overwrite: bool,
}

#[derive(Parser, Debug)]
pub struct RemoveArgs {
    pub id: String,
    #[arg(
        long,
        help = "Also delete all calendars and addressbooks it owns, for everyone they are shared with. Cannot be undone"
    )]
    pub delete_collections: bool,
}

#[derive(Parser, Debug)]
pub struct SetDisabledArgs {
    pub id: String,
}

#[derive(Parser, Debug)]
pub struct ForgetAliasArgs {
    pub alias: String,
}

#[derive(Parser, Debug)]
pub struct EditArgs {
    pub id: String,
    // This argument is just there so that we can create a user password in an integration test
    // environment
    #[arg(long, hide = true)]
    pub for_testing_password_from_arg: Option<String>,
    #[arg(long, help = "Ask for password input")]
    pub password: bool,
    #[arg(
        long,
        help = "Remove password (If you only want to use OIDC for example)"
    )]
    pub remove_password: bool,
    #[arg(short, long, help = "Change principal displayname")]
    pub name: Option<String>,
    #[arg(value_enum, short, long, help = "Change the principal type")]
    pub principal_type: Option<PrincipalType>,
    #[arg(
        long,
        help = "Set the e-mail address (others can share with this address)"
    )]
    pub email: Option<String>,
    #[arg(long, help = "Remove the e-mail address", conflicts_with = "email")]
    pub remove_email: bool,
}

#[derive(Debug, Subcommand)]
pub enum PrincipalsCommand {
    List,
    Create(CreateArgs),
    Remove(RemoveArgs),
    Edit(EditArgs),
    #[command(about = "Block sign-in, existing sessions and app tokens. Deletes nothing")]
    Disable(SetDisabledArgs),
    #[command(about = "Undo disable: sessions and app tokens work again")]
    Enable(SetDisabledArgs),
    #[command(
        about = "Give principals other ids, with all they have. Stop the server first",
        long_about = "Give principals other ids, with everything that belongs to them: all of them or, after an error, none.\n\nThe old id stays valid for the devices that were set up with it. It is refused if the new id belongs to a principal that is not empty. Moves that were done before are skipped. Stop the server first."
    )]
    Move(MoveArgs),
    #[command(
        about = "Forget an id a principal had before it was moved. Devices that use it have to be set up again"
    )]
    ForgetAlias(ForgetAliasArgs),
    Membership(MembershipArgs),
    AppToken(AppTokenArgs),
}

#[allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::too_many_lines
)]
pub async fn cmd_principals(args: PrincipalsArgs, config: Config) -> anyhow::Result<()> {
    let args = match args.command {
        PrincipalsCommand::Move(args) => return cmd_move(args, &config).await,
        command => PrincipalsArgs { command },
    };
    let (_, _, _, principal_store, share_store, _) =
        get_data_stores(true, &config.data_store).await?;
    match args.command {
        PrincipalsCommand::List => {
            let aliases = principal_store.get_aliases().await?;
            for principal in principal_store.get_principals().await? {
                let earlier: Vec<_> = aliases
                    .iter()
                    .filter(|(_, id)| *id == principal.id)
                    .map(|(alias, _)| alias.as_str())
                    .collect();
                let earlier = if earlier.is_empty() {
                    String::new()
                } else {
                    format!(" (earlier: {})", earlier.join(", "))
                };
                println!(
                    "{} (displayname={}) [{}]{}{earlier}",
                    principal.id,
                    principal.displayname.unwrap_or_default(),
                    principal.principal_type,
                    if principal.disabled { " disabled" } else { "" }
                );
            }
        }
        PrincipalsCommand::Create(CreateArgs {
            id,
            principal_type,
            name,
            password,
            for_testing_password_from_arg,
            overwrite,
        }) => {
            let password = if let Some(pass) = for_testing_password_from_arg {
                Some(pass)
            } else if password {
                Some(prompt_password_or_read_stdio()?)
            } else {
                None
            };
            let password = password.map(|password| {
                let salt = SaltString::generate();
                Secret::from(
                    argon2::Argon2::default()
                        .hash_password_with_salt(password.as_bytes(), salt.as_bytes())
                        .unwrap()
                        .to_string(),
                )
            });

            principal_store
                .insert_principal(
                    Principal {
                        id,
                        displayname: name,
                        principal_type: principal_type.unwrap_or_default(),
                        password,
                        memberships: vec![],
                        disabled: false,
                    },
                    overwrite,
                )
                .await?;
            println!("Principal created");
        }
        PrincipalsCommand::Remove(RemoveArgs {
            id,
            delete_collections,
        }) => {
            if delete_collections {
                principal_store
                    .remove_principal_and_collections(&id)
                    .await?;
            } else {
                principal_store.remove_principal(&id).await?;
            }
            println!("Principal {id} removed");
        }
        PrincipalsCommand::Disable(SetDisabledArgs { id }) => {
            principal_store.set_principal_disabled(&id, true).await?;
            println!("Principal {id} disabled");
        }
        PrincipalsCommand::Enable(SetDisabledArgs { id }) => {
            principal_store.set_principal_disabled(&id, false).await?;
            println!("Principal {id} enabled");
        }
        PrincipalsCommand::Move(_) => unreachable!("handled above"),
        PrincipalsCommand::ForgetAlias(ForgetAliasArgs { alias }) => {
            principal_store.remove_alias(&alias).await?;
            println!("{alias} is no alias any more");
        }
        PrincipalsCommand::Edit(EditArgs {
            id,
            remove_password,
            password,
            name,
            principal_type,
            for_testing_password_from_arg,
            email,
            remove_email,
        }) => {
            let mut principal = principal_store
                .get_principal(&id)
                .await?
                .unwrap_or_else(|| panic!("Principal {id} does not exist"));

            if remove_password {
                principal.password = None;
            }

            let password = if let Some(pass) = for_testing_password_from_arg {
                Some(pass)
            } else if password {
                Some(prompt_password_or_read_stdio()?)
            } else {
                None
            };
            let password = password.map(|password| {
                let salt = SaltString::generate();
                Secret::from(
                    argon2::Argon2::default()
                        .hash_password_with_salt(password.as_bytes(), salt.as_bytes())
                        .unwrap()
                        .to_string(),
                )
            });
            if password.is_some() {
                principal.password = password;
            }

            if name.is_some() {
                principal.displayname = name;
            }
            if let Some(principal_type) = principal_type {
                principal.principal_type = principal_type;
            }
            principal_store.insert_principal(principal, true).await?;
            if email.is_some() || remove_email {
                share_store
                    .set_principal_email(&id, email.as_deref())
                    .await?;
            }
            println!("Principal {id} updated");
        }
        PrincipalsCommand::Membership(args) => {
            cmd_membership(principal_store.as_ref(), args).await?;
        }
        PrincipalsCommand::AppToken(args) => {
            cmd_app_token(principal_store.as_ref(), args).await?;
        }
    }
    Ok(())
}
