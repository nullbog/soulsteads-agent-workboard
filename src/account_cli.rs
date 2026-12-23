use agent_workboard::accounts::{Accounts, Change, Error, MAX_PASSWORD, Role};
use clap::Subcommand;
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal, Read},
    path::Path,
};

#[derive(clap::Args)]
pub struct Args {
    /// Authenticate lifecycle commands as this local human account administrator.
    #[arg(long, value_name = "USERNAME", global = true)]
    r#as: Option<String>,
    #[command(subcommand)]
    command: AccountCommand,
}

#[derive(Subcommand)]
enum AccountCommand {
    /// Create the first account administrator; stdin: initial password.
    Bootstrap { username: String },
    /// Prepare or renew an unused first-owner browser enrollment code locally.
    IssueEnrollment,
    /// List account names, roles and status; stdin: administrator password.
    List,
    /// Create a named account; stdin: administrator password, then new password.
    Create { username: String, role: Role },
    /// Change an account's role and revoke its sessions; stdin: administrator password.
    SetRole { username: String, role: Role },
    /// Change a password and revoke its sessions; stdin: administrator and new passwords.
    SetPassword { username: String },
    /// Disable an account and revoke its sessions; stdin: administrator password.
    Disable { username: String },
    /// Enable an account; stdin: administrator password.
    Enable { username: String },
    /// Revoke all sessions for an account; stdin: administrator password.
    RevokeSessions { username: String },
}
impl Args {
    pub fn run(self, dir: Option<&Path>, api_key: bool) -> Result<(), Value> {
        if api_key {
            return Err(crate::invalid(
                "Accounts require local operator mode without an API key",
            ));
        }
        let dir = dir.ok_or_else(|| crate::invalid("Accounts require --human-auth-dir"))?;
        if matches!(self.command, AccountCommand::IssueEnrollment) {
            if self.r#as.is_some() || !io::stdout().is_terminal() {
                return Err(crate::invalid(
                    "Enrollment issuance requires a local terminal and no --as",
                ));
            }
            let code = Accounts::issue_enrollment(dir)
                .map_err(|error| crate::invalid(error.to_string()))?;
            println!("One-time enrollment code (valid for 30 minutes): {code}");
            println!("Open the Workboard human sign-in page to create the first owner account.");
            return Ok(());
        }
        let bootstrap = matches!(self.command, AccountCommand::Bootstrap { .. });
        if bootstrap == self.r#as.is_some() {
            return Err(crate::invalid(
                "Use --as USERNAME for lifecycle commands, not bootstrap",
            ));
        }
        let count = if matches!(
            self.command,
            AccountCommand::Create { .. } | AccountCommand::SetPassword { .. }
        ) {
            2
        } else {
            1
        };
        if io::stdin().is_terminal() {
            return Err(crate::invalid(
                "Pipe passwords from a non-echoing prompt or a private secret source",
            ));
        }
        let mut input = String::new();
        let bound = (MAX_PASSWORD + 1) * count;
        io::stdin()
            .take((bound + 1) as u64)
            .read_to_string(&mut input)
            .map_err(|_| crate::invalid("Could not read passwords from stdin"))?;
        let passwords: Vec<_> = input
            .strip_suffix('\n')
            .unwrap_or(&input)
            .split('\n')
            .collect();
        if input.len() > bound
            || passwords.len() != count
            || passwords.iter().any(|s| s.len() > MAX_PASSWORD)
        {
            return Err(crate::invalid(
                "Expected one bounded password per input line",
            ));
        }
        let result = self
            .apply(dir, &passwords)
            .map_err(|error| crate::invalid(error.to_string()))?;
        println!("{}", json!({"ok":true,"result":result}));
        Ok(())
    }

    fn apply(self, dir: &Path, passwords: &[&str]) -> Result<Value, Error> {
        if let AccountCommand::Bootstrap { username } = self.command {
            Accounts::bootstrap(dir, &username, passwords[0])?;
        } else {
            let accounts = Accounts::open(dir)?;
            let operator = self.r#as.as_deref().expect("validated local operator");
            let (target, change) = match &self.command {
                AccountCommand::Bootstrap { .. } | AccountCommand::IssueEnrollment => {
                    unreachable!()
                }
                AccountCommand::List => {
                    return accounts
                        .list(operator, passwords[0])
                        .map(|rows| json!(rows));
                }
                AccountCommand::Create { username, role } => {
                    (username, Change::Create(*role, passwords[1]))
                }
                AccountCommand::SetRole { username, role } => (username, Change::Role(*role)),
                AccountCommand::SetPassword { username } => {
                    (username, Change::Password(passwords[1]))
                }
                AccountCommand::Disable { username } => (username, Change::Enable(false)),
                AccountCommand::Enable { username } => (username, Change::Enable(true)),
                AccountCommand::RevokeSessions { username } => (username, Change::Revoke),
            };
            accounts.change(operator, passwords[0], target, change)?;
        }
        Ok(json!(null))
    }
}
