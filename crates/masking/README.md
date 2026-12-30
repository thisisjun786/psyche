# The default text policy

`psys-masking` passes text through unchanged. Automatic masking is off
([0010](../../docs/decisions/0010-protect-the-act-not-the-tool.md)), so the crate holds no detector and needs no other package.

- `model_content` and `file_content` return their input.
- `undecided_start`, `discardable_prefix` and `continues_line` tell a stream that no text has to wait.
- `marker_len` recognizes `SECRET` and `KEY_MASK`, the markers earlier versions wrote in place of a value.

If the owner names a narrow rule to bring back, it belongs here with a test for the harm and a test for the ordinary text it must not touch.

**Unstable.** Any name here may change.

## Verification

- `cargo test --locked -p psys-masking`
