//! `rosz call`: 调一次服务, 打印应答.

use std::process::ExitCode;
use std::time::Duration;

use rosz_access::Session;
use serde_json::Value as Json;

use crate::request::{Target, to_message};
use crate::{Failure, print_line};

pub async fn run(session: &Session, target: &Target, json: &Json, timeout: Duration) -> Result<ExitCode, Failure> {
    let srv_type = target.resolve_type("服务", &session.services())?;
    let client = session.create_client(&srv_type, &target.name).await?;
    let request = to_message(&session.registry(), &format!("{}_Request", client.srv_type()), json)?;
    let response = client.call(&request, Some(timeout)).await?;
    print_line(&response.to_json());
    Ok(ExitCode::SUCCESS)
}
