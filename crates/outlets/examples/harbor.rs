// SPDX-License-Identifier: MIT
//! A local host for exercising a single session without a model or a tool.
use psyche_outlets::{
    Owner,
    host::{Delivery, Slot, Work, max_request_bytes},
};
use serde_json::{Value, json};
use std::io::{self, BufRead, Read, Write};

struct Harbor {
    run: String,
    note: String,
    stopped: bool,
}

impl Work for Harbor {
    fn words(&mut self, when: Delivery, text: &str) -> bool {
        if when == Delivery::Immediate {
            self.note.clear();
        } else {
            self.note.push(' ');
        }
        self.note.push_str(text);
        true
    }

    fn stop(&mut self) {
        self.stopped = true;
    }
}

fn main() -> io::Result<()> {
    let owner = Owner::new("Harbor", "keeper", "mara").unwrap();
    let mut slot = Slot::new(owner, "pier").unwrap();
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut emit = |event: Value| {
        writeln!(output, "{event}")?;
        output.flush()
    };
    emit(slot.ready())?;
    let mut line = Vec::new();
    let mut seq = 0;
    loop {
        line.clear();
        if input
            .by_ref()
            .take(max_request_bytes())
            .read_until(b'\n', &mut line)?
            == 0
        {
            break;
        }
        let frame = if line.ends_with(b"\n") {
            serde_json::from_slice(&line).unwrap_or(Value::Null)
        } else {
            input.skip_until(b'\n')?;
            Value::Null
        };
        if let Some(reply) = slot.request(&frame, |_, run, text| {
            Some(Harbor {
                run: run.into(),
                note: text.into(),
                stopped: false,
            })
        }) {
            emit(reply)?;
        } else if let Some(work) = slot.work().filter(|work| work.stopped) {
            seq += 1;
            let stop = json!({"type":"stopped","seq":seq,"run":work.run});
            if slot.finish(&stop) {
                emit(stop)?;
            }
        }
    }
    if let Some(work) = slot.work() {
        let answer = json!({"type":"done","seq":seq+1,"run":work.run,"answer":work.note});
        if slot.finish(&answer) {
            emit(answer)?;
        }
    }
    Ok(())
}
