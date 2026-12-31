use crate::cli::{Cli, PolicyAction, PolicyArgs};
use crate::error::AppError;
use crate::output::CommandOutput;
use crate::policy::load_effective_policy;
use crate::service_config;

pub async fn run(cli: &Cli, args: &PolicyArgs) -> Result<CommandOutput, AppError> {
    match &args.action {
        PolicyAction::Show => {
            let loaded = load_effective_policy(&service_config(cli))?;
            Ok(CommandOutput::PolicyShow(loaded))
        }
    }
}
