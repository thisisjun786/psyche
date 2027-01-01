// SPDX-License-Identifier: AGPL-3.0-only
use psys_surface::{Element, ElementId, Look, SignInForm};

fn look(elements: &[(usize, &str, &str)]) -> Look {
    let element = |(at, (depth, role, state)): (usize, &(usize, &str, &str))| Element {
        id: ElementId(at.to_string()),
        depth: *depth,
        role: (*role).into(),
        name: String::new(),
        value: None,
        states: vec![(*state).into()],
    };
    Look {
        elements: elements.iter().enumerate().map(element).collect(),
        ..Look::default()
    }
}

fn id(at: usize) -> ElementId {
    ElementId(at.to_string())
}

#[test]
fn a_form_takes_nothing_from_the_windows_beside_it() {
    let form = SignInForm::find(&look(&[
        (0, "window", ""),
        (1, "textbox", ""),
        (0, "window", ""),
        (1, "group", ""),
        (2, "textbox", "protected"),
        (0, "window", ""),
        (1, "button", ""),
    ]));
    let alone = SignInForm {
        account: None,
        secret: id(4),
        send: None,
    };
    assert_eq!(form, Some(alone));
}

#[test]
fn a_form_takes_its_own_fields_and_a_button_that_works() {
    let form = SignInForm::find(&look(&[
        (0, "RootWebArea", ""),
        (1, "textbox", ""),
        (1, "group", ""),
        (2, "textbox", "protected"),
        (1, "button", "disabled"),
        (1, "button", ""),
    ]));
    let whole = SignInForm {
        account: Some(id(1)),
        secret: id(3),
        send: Some(id(5)),
    };
    assert_eq!(form, Some(whole));
    let twice = [(0, "textbox", "protected"), (0, "textbox", "protected")];
    assert_eq!(SignInForm::find(&look(&twice)), None);
}

#[test]
fn a_locked_account_stays_and_no_other_field_takes_its_place() {
    for state in ["disabled", "readonly"] {
        let form = SignInForm::find(&look(&[
            (0, "window", ""),
            (1, "searchbox", ""),
            (1, "textbox", state),
            (1, "textbox", "protected"),
            (1, "button", ""),
        ]));
        let secret_only = SignInForm {
            account: None,
            secret: id(3),
            send: Some(id(4)),
        };
        assert_eq!(form, Some(secret_only));
    }
}
