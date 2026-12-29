// SPDX-License-Identifier: AGPL-3.0-only
//! Ask the client's agent mode how much included usage is left. No session is
//! opened, so no model runs and none of the agent's tools can act.
use super::{GRACE, Trouble, command, configure, scratch};
use crate::live::{
    failure::later,
    subscription::{
        CLIENT, PAID, clock, fatal,
        process::Process,
        slots::{Halt, Report, Slot, Window},
    },
};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

const WAIT: Duration = Duration::from_secs(20);
struct Allowance {
    window: Window,
    /// Whether the account could continue past its limit for money.
    payable: bool,
}

/// Confirm that included usage will answer, and report the room left.
pub(super) async fn clear(program: &Path, slot: &Slot) -> Result<(), Halt> {
    let asked = tokio::time::timeout(WAIT, ask(program, slot)).await;
    let reply = asked.unwrap_or_else(|_| Err(later().into()))?;
    let allowance = read(&reply, clock::now()).ok_or_else(|| Halt::from(fatal(PAID)))?;
    // Even one request can cross a limit, so room left is not enough.
    if allowance.payable {
        return Err(fatal(PAID).into());
    }
    slot.report(Report::Headroom {
        name: "included".into(),
        window: allowance.window,
        payable: false,
    });
    Ok(())
}

async fn ask(program: &Path, slot: &Slot) -> Result<Value, Halt> {
    let scratch = scratch()?;
    let mut command = command(program, slot, scratch.path())?;
    configure(scratch.path(), None)?;
    command.args(["agent", "--no-leader", "stdio"]);
    let mut process = Process::spawn(command, scratch, |_| {})
        .map_err(|_| Halt::from(fatal(CLIENT)))?
        .with_grace(GRACE);
    let hello = json!({"protocolVersion":1, "clientCapabilities":{
        "fs":{"readTextFile":false,"writeTextFile":false}, "terminal":false}});
    call(&mut process, 1, "initialize", hello)
        .await?
        .map_err(|_| fatal(CLIENT))?;
    // Only the stored sign-in. The other methods include an API key.
    let sign_in = json!({"methodId":"cached_token", "_meta":{"headless":true}});
    if call(&mut process, 2, "authenticate", sign_in)
        .await?
        .is_err()
    {
        return Err(Trouble::SignIn.stop(slot));
    }
    let reply = call(&mut process, 3, "_x.ai/billing", json!({})).await?;
    Ok(reply.map_err(|_| fatal(PAID))?)
}

/// One request. The inner error is the agent's own refusal.
async fn call(
    process: &mut Process,
    id: u64,
    method: &str,
    params: Value,
) -> Result<Result<Value, ()>, Halt> {
    process.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}).to_string());
    loop {
        let line = process.line().await.ok_or_else(|| fatal(CLIENT))?;
        let Ok(mut message) = serde_json::from_str::<Value>(&line) else {
            return Err(fatal(CLIENT).into());
        };
        // Notifications arrive in between. A request from the agent is never served.
        if message["id"] == id && message["method"].is_null() {
            return Ok(match message["result"].take() {
                Value::Null => Err(()),
                result => Ok(result),
            });
        }
    }
}

/// Zero amounts are left out of the reply, but the usage period never is.
fn read(reply: &Value, now: u64) -> Option<Allowance> {
    let reply = reply.get("result").unwrap_or(reply);
    let config = &reply["config"];
    let period = &config["currentPeriod"];
    let used = match &config["creditUsagePercent"] {
        Value::Null => 0.0,
        percent => percent.as_f64()? / 100.0,
    };
    let reset_at = clock::parse(period["end"].as_str()?)?;
    // A finished period says nothing about the current one.
    if used < 0.0 || reset_at <= now {
        return None;
    }
    // An amount in an unknown form counts as money that can be spent.
    let some = |amount: &Value| {
        let value = amount.get("val").unwrap_or(amount);
        match value {
            Value::Null => false,
            Value::Object(fields) => !fields.is_empty(),
            Value::String(text) => text.parse::<f64>().map_or(true, |n| n > 0.0),
            value => value.as_f64().is_none_or(|n| n > 0.0),
        }
    };
    Some(Allowance {
        window: Window {
            family: None,
            used,
            reset_at: Some(reset_at),
            weekly: period["type"].as_str()?.contains("WEEKLY"),
        },
        payable: some(&config["onDemandCap"])
            || some(&config["prepaidBalance"])
            || reply["on_demand_enabled"] == true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_complete_reply_shows_the_room_left_and_whether_more_costs_money() {
        let period = json!({"type":"USAGE_PERIOD_TYPE_WEEKLY","end":"2100-01-01T00:00:00Z"});
        for (config, expected) in [
            (json!({"currentPeriod":period}), Some((0.0, false))),
            (
                json!({"currentPeriod":period,"creditUsagePercent":42.5,"onDemandCap":{"val":0},
                    "prepaidBalance":{"val":0}}),
                Some((0.425, false)),
            ),
            (
                json!({"currentPeriod":period,"onDemandCap":{"val":"500"}}),
                Some((0.0, true)),
            ),
            (
                json!({"currentPeriod":period,"prepaidBalance":{"val":1}}),
                Some((0.0, true)),
            ),
            (
                json!({"currentPeriod":period,"onDemandCap":{"cents":5}}),
                Some((0.0, true)),
            ),
            (json!({"creditUsagePercent":1}), None),
            (
                json!({"currentPeriod":period,"creditUsagePercent":-1}),
                None,
            ),
            (
                json!({"currentPeriod":{"type":"WEEKLY","end":"1970-01-01T00:00:00Z"}}),
                None,
            ),
            (
                json!({"currentPeriod":period,"creditUsagePercent":"low"}),
                None,
            ),
            (Value::Null, None),
        ] {
            for reply in [
                json!({"config":config}),
                json!({"result":{"config":config}}),
            ] {
                let read = read(&reply, 1).map(|a| (a.window.used, a.payable));
                assert_eq!(read, expected, "{reply}");
            }
        }
        let enabled = json!({"config":{"currentPeriod":period},"on_demand_enabled":true});
        assert!(read(&enabled, 1).unwrap().payable);
    }
}
