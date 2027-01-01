// SPDX-License-Identifier: AGPL-3.0-only
//! The worker's side. QuickJS brings the language and none of the modules
//! that reach the computer, and the process gives up what they would need.
use super::wire::{self, HELLO, Proposal, Start, Step};
use crate::output::MAX_BYTES;
use psys_outlets::script::{MAX_BATCH, MAX_CODE, MAX_KEY, MAX_OUTPUT, MAX_STORE, MAX_VALUE};
use rquickjs::{
    CatchResultExt, CaughtError, Context, Ctx, Error, Exception, Function, Object, Runtime,
};
use rquickjs::{Value, context::EvalOptions};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::process::ExitCode;
use std::rc::Rc;
use std::time::{Duration, Instant};

pub const TIMED_OUT: &str = "it ran out of computing time, so check for an endless loop";
const MEMORY: usize = 128 * 1024 * 1024;
/// The engine's frames are several times larger without optimization, so a debug
/// build needs more room for the same depth of script.
const STACK: usize = if cfg!(debug_assertions) { 2048 } else { 512 } * 1024;
/// Characters of calls sent together, and of one call. A character takes at most
/// three bytes, so both stay below `wire::FROM_WORKER`.
const SHARE: usize = MAX_BYTES / 2;
const MOST: usize = 2 * MAX_BYTES;
const CUT: &str = "\n[The rest was cut. Filter or aggregate inside the program and return only the fields you need, not raw tool output.]";
/// Bytes of an error message. A thrown one can hold a whole tool result.
const MAX_REASON: usize = 1024;

pub fn serve() -> ExitCode {
    if drop_reach().is_err() || !say(HELLO.as_bytes()) || !say(b"\n") {
        return ExitCode::FAILURE;
    }
    let Some(start) = hear().and_then(|line| serde_json::from_str::<Start>(&line).ok()) else {
        return ExitCode::FAILURE;
    };
    if say(&wire::line(&run(&start))) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// The two pipes stay open. After this the process can open no file or socket
/// and start no other process, even if the engine had a defect.
fn drop_reach() -> io::Result<()> {
    let none = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    for limit in [
        libc::RLIMIT_NOFILE,
        libc::RLIMIT_NPROC,
        libc::RLIMIT_FSIZE,
        libc::RLIMIT_CORE,
    ] {
        // SAFETY: setrlimit only reads the struct, which outlives the call.
        if unsafe { libc::setrlimit(limit, &raw const none) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn say(bytes: &[u8]) -> bool {
    let mut out = io::stdout().lock();
    out.write_all(bytes).and_then(|()| out.flush()).is_ok()
}

fn hear() -> Option<String> {
    wire::read(&mut io::stdin().lock(), wire::FROM_HOST)
}

/// Printed text, cut at the limit.
#[derive(Default)]
struct Output {
    text: String,
    cut: bool,
}

/// What the script asks the host to keep.
#[derive(Default, serde::Deserialize)]
struct Changes {
    set: BTreeMap<String, Option<String>>,
    read: Vec<String>,
}

impl Output {
    fn line(&mut self, line: &str) {
        if self.cut {
            return;
        }
        if !self.text.is_empty() {
            self.text.push('\n');
        }
        self.text.push_str(line);
        self.shorten(MAX_OUTPUT);
    }

    fn shorten(&mut self, room: usize) {
        if self.text.len() > room {
            if self.cut {
                self.text.truncate(self.text.len() - CUT.len());
            }
            let room = room.saturating_sub(CUT.len());
            self.text.truncate(self.text.floor_char_boundary(room));
            self.text.push_str(CUT);
            self.cut = true;
        }
    }

    /// Add the returned value. It matters more than what was printed, which
    /// keeps at most half of the room if both do not fit.
    fn value(
        &mut self,
        text: String,
        overflow: impl FnOnce(&str, usize) -> Result<String, String>,
    ) -> Result<(), String> {
        let half = MAX_OUTPUT / 2 - 1;
        let printed = if self.text.is_empty() {
            0
        } else {
            self.text.len() + 1
        };
        let room = MAX_OUTPUT - printed.min(half + 1);
        let text = if text.len() > room {
            overflow(&text, room)?
        } else {
            text
        };
        if printed > 0 {
            self.shorten(MAX_OUTPUT - text.len() - 1);
            self.text.push('\n');
        }
        self.text.push_str(&text);
        Ok(())
    }
}

fn run(start: &Start) -> Step {
    let output = Rc::new(RefCell::new(Output::default()));
    let ended = if start.code.len() > MAX_CODE {
        Err(format!("the code is longer than {MAX_CODE} bytes"))
    } else {
        evaluate(start, &output)
    };
    let output = std::mem::take(&mut output.borrow_mut().text);
    match ended {
        Ok(Changes { set, read }) => Step::Done { output, set, read },
        Err(mut reason) => {
            if reason.len() > MAX_REASON {
                reason.truncate(reason.floor_char_boundary(MAX_REASON));
                reason.push_str("... [The rest of the error was cut.]");
            }
            Step::Failed { reason, output }
        }
    }
}

fn evaluate(start: &Start, output: &Rc<RefCell<Output>>) -> Result<Changes, String> {
    let broken = |error: Error| format!("the script engine is not available: {error}");
    let runtime = Runtime::new().map_err(broken)?;
    runtime.set_memory_limit(MEMORY);
    runtime.set_max_stack_size(STACK);
    let deadline = Rc::new(Cell::new(Instant::now() + Duration::from_millis(start.ms)));
    let late = {
        let deadline = deadline.clone();
        move || Instant::now() >= deadline.get()
    };
    runtime.set_interrupt_handler(Some(Box::new(late.clone())));
    let context = Context::full(&runtime).map_err(broken)?;
    context.with(|ctx| {
        script(&ctx, start, output, &deadline, &late).map_err(|reason| {
            // An interrupt looks like any other failure of the program.
            if late() { TIMED_OUT.into() } else { reason }
        })
    })
}

fn script(
    ctx: &Ctx<'_>,
    start: &Start,
    output: &Rc<RefCell<Output>>,
    deadline: &Rc<Cell<Instant>>,
    late: &dyn Fn() -> bool,
) -> Result<Changes, String> {
    let code = &start.code;
    let deadline = deadline.clone();
    let send = move |ctx: Ctx<'_>, calls: String| -> rquickjs::Result<String> {
        let calls: Vec<Proposal> = serde_json::from_str(&calls)
            .map_err(|_| Exception::throw_type(&ctx, "The arguments must be plain JSON values"))?;
        let asked = Instant::now();
        // Without its host the script has nothing left to do.
        let reply = say(&wire::line(&Step::Calls(calls)))
            .then(hear)
            .flatten()
            .unwrap_or_else(|| std::process::exit(1));
        deadline.set(deadline.get() + asked.elapsed());
        Ok(reply)
    };
    let printed = output.clone();
    let print = move |line: String| printed.borrow_mut().line(&line);
    let size = |text: String| text.len();
    let host = || -> rquickjs::Result<Object<'_>> {
        let limits = Object::new(ctx.clone())?;
        for (name, value) in [
            ("batch", MAX_BATCH),
            ("share", SHARE),
            ("most", MOST),
            ("key", MAX_KEY),
            ("value", MAX_VALUE),
            ("store", MAX_STORE),
        ] {
            limits.set(name, value)?;
        }
        let stored = serde_json::to_string(&start.stored).expect("a map of text");
        ctx.eval::<Function<'_>, _>(include_str!("prelude.js"))?
            .call((
                Function::new(ctx.clone(), send)?,
                Function::new(ctx.clone(), print)?,
                Function::new(ctx.clone(), size)?,
                stored,
                limits,
            ))
    };
    let host = host().catch(ctx).map_err(|error| explain(error, None))?;
    let part = |name: &str| {
        host.get::<_, Function<'_>>(name)
            .catch(ctx)
            .map_err(|e| explain(e, None))
    };
    let (show, flush) = (part("show")?, part("flush")?);
    // Send what waits, once nothing else can go on. False if nothing did.
    let sent = || {
        flush
            .call::<_, bool>(())
            .catch(ctx)
            .map_err(|e| explain(e, None))
    };
    // A function body lets the program use both `await` and `return`. The
    // opening shares its first line, so reported lines stay right.
    let mut options = EvalOptions::default();
    options.strict = false;
    options.filename = Some("script.js".into());
    let failed = |error| explain(error, Some(&show));
    let promise = ctx
        .eval_with_options::<rquickjs::Promise<'_>, _>(
            format!("(async () => {{{code}\n}})()"),
            options,
        )
        .catch(ctx)
        .map_err(failed)?;
    let value: Value<'_> = loop {
        match promise.finish().catch(ctx) {
            Err(CaughtError::Error(Error::WouldBlock)) if sent()? => {}
            ended => break ended.map_err(failed)?,
        }
    };
    // Work that the script started and did not await ends as well.
    // Nothing settles this promise, so waiting for it runs all that is left.
    let (never, ..) = ctx.promise().catch(ctx).map_err(failed)?;
    loop {
        let _ = never.finish::<Value<'_>>();
        if late() {
            return Err(TIMED_OUT.into());
        }
        if !sent()? {
            break;
        }
    }
    let changes: String = part("changes")?.call(()).catch(ctx).map_err(failed)?;
    if !value.is_undefined() {
        let text: String = show.call((value,)).catch(ctx).map_err(failed)?;
        output.borrow_mut().value(text, |text, room| {
            part("overflow")?
                .call((text, room))
                .catch(ctx)
                .map_err(failed)
        })?;
    }
    serde_json::from_str(&changes).map_err(|_| "the store holds text that is not valid".into())
}

fn explain<'js>(error: CaughtError<'js>, show: Option<&Function<'js>>) -> String {
    match error {
        CaughtError::Exception(exception) => {
            let name = exception.as_object().get::<_, String>("name").ok();
            let message = [name, exception.message()]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(": ");
            // The first frame of the script names the line.
            let place = exception.stack().and_then(|stack| {
                let line = stack.lines().find(|line| line.contains("script.js"))?;
                let at = line.rsplit("script.js:").next()?;
                Some(at.split([':', ')']).next()?.to_owned())
            });
            match place {
                Some(line) => format!("{message} (line {line})"),
                None => message,
            }
        }
        CaughtError::Value(value) => {
            // Such as the reply of a call that failed.
            let text = show.and_then(|show| show.call::<_, String>((value,)).ok());
            text.unwrap_or_else(|| "it threw a value that is not an error".into())
        }
        CaughtError::Error(Error::WouldBlock) => {
            "it waited for a promise that nothing settles".into()
        }
        CaughtError::Error(error) => error.to_string(),
    }
}
