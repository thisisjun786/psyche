# Masking secrets in text

A field name first tells the masker how much evidence it needs. For
example, a password can be a short word, while a plain key can also be the
name of a setting. Masking replaces the value and keeps the field name.

## YAML tags and anchors

For a single unquoted word, the field must start a line, optionally after
indentation, a list dash or a displayed line number. The name can be in
quotes. The marker and value must follow the colon on that line.

- The built-in scalar tags `!!str`, `!!int`, `!!float`, `!!bool`, `!!null`,
  `!!binary` and `!!timestamp` can precede a value ending at the line
  boundary, a comma or a semicolon.
- An anchor such as `&login` requires the value to end the line, allowing
  trailing spaces or tabs. A built-in tag may appear on either side of it.
  For example, `password: &login !!str summer` becomes
  `password: &login !!str «redacted-secret»`.
- A custom tag can name a reference. Both `password: !secret name` and
  `Password: !Ref Name` stay readable. So does a Rust type like `token: &str`.

Quoted values have their own boundaries and can still follow custom tags
or anchors. In all cases the usual checks for the field and value apply.
