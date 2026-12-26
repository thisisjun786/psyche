use psyche_behavior::{Behavior, Definition, Invalid};
use psyche_outlets::Owner;

const HARBOR: Definition<'static> = Definition {
    product: "Harbor",
    rules: "",
    name: "Mira",
    voice: "Plain and short.",
    duties: "Keep the repository healthy.",
    method: "Review changes.",
    needs: &[],
};
const TOOLS: &[&str] = &["read", "edit", "shell"];

#[test]
fn quoted_prose_reaches_the_agent_unchanged() {
    for method in [
        "Never push to `main`.",
        "Start with `README.md`.",
        "Use `git` through `shell`.",
        "Answer `null` when a field is unknown.",
        "Answer like this:\n```json\n{\"a\":1}\n```\nand use `read`.",
        "A literal backtick looks like `.",
        "Call `send_mail(to, text)` when done.",
    ] {
        let agent = Definition { method, ..HARBOR };
        let instructions = agent.compile(TOOLS).unwrap();
        assert!(instructions.ends_with(method));
        assert_eq!(instructions, agent.compile(&[]).unwrap());
    }
}

#[test]
fn a_required_tool_with_arguments_is_checked_by_name_only() {
    let agent = Definition {
        method: "Call `send_mail(to, text)` when done.",
        needs: &["send_mail"],
        ..HARBOR
    };
    assert_eq!(
        agent.compile(TOOLS),
        Err(Invalid::Unavailable("send_mail".into()))
    );
    let optional = Definition {
        needs: &[],
        ..agent
    };
    assert_eq!(
        agent.compile(&["send_mail"]).unwrap(),
        optional.compile(TOOLS).unwrap()
    );
}

#[test]
fn an_unmentioned_requirement_blocks_session_creation() {
    let owner = Owner::new("harbor", "visitor", "mira").unwrap();
    let agent = Definition {
        needs: &["read", "audit"],
        ..HARBOR
    };
    assert_eq!(
        Behavior::new(owner.clone(), agent, TOOLS).err(),
        Some(Invalid::Unavailable("audit".into()))
    );
    assert!(Behavior::new(owner, agent, &["read", "audit"]).is_ok());
}

#[test]
fn required_names_are_nonblank_and_count_toward_the_budget() {
    for (tool, expected) in [
        (" ", Invalid::Missing("tool name in needs")),
        (&"x".repeat(psyche_behavior::MAX_BYTES), Invalid::Oversize),
    ] {
        let agent = Definition {
            needs: &[tool],
            ..HARBOR
        };
        assert_eq!(agent.compile(&[tool]), Err(expected));
    }
}
