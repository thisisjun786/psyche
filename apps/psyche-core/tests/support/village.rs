// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

/// Everyone went to bed an hour ago, after a day nobody ran.
pub fn village() -> Value {
    let hour = 3_600_000;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let minute = |at: u64| at / 60_000 % 1440;
    let begin = (now - 10 * hour) / 60_000 * 60_000;
    let person = |id: &str| {
        json!({"id":id,"name":id,"character":"Gardener","voice":"plain","home":"garden",
            "wakes":minute(begin),"sleeps":minute(now - hour)})
    };
    json!({"begin":begin,"utc_offset_min":0,"cast":[person("a"), person("b")],
        "places":[{"id":"garden","name":"Garden"}]})
}
