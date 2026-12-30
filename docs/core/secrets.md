# Masking secrets in text

Psyche does not run these rules. Automatic masking is off until the owner sets a
boundary ([0010](../decisions/0010-protect-the-act-not-the-tool.md)). A program can
call them through `psys_masking::rules`.

A field name first tells the masker how much evidence it needs. For
example, a password can be a short word, while a plain key can also be the
name of a setting. Masking replaces the value and keeps the field name.

## YAML tags and anchors

For a single unquoted word, the field must start a line, optionally after
indentation, a list dash or a displayed line number. The name can be in
quotes. The marker and value must follow the colon on that line.

- After a built-in scalar tag (`!!str`, `!!int`, `!!float`, `!!bool`,
  `!!null`, `!!binary` or `!!timestamp`), the first word is the value.
  A space, tab, comma, semicolon or line ending closes it. For example,
  `비밀번호: !!str summer # note` becomes `비밀번호: !!str «redacted-secret» # note`.
- An anchor such as `&login` requires the value to end the line, allowing
  trailing spaces or tabs. A built-in tag may appear on either side of it.
  Without a tag, the Rust borrow forms `&mut` and `&dyn` stay readable.
  For example, `password: &login !!str summer` becomes
  `password: &login !!str «redacted-secret»`.
- A custom tag can name a reference. Both `password: !secret name` and
  `Password: !Ref Name` stay readable. So does a Rust type like `token: &str`.

Quoted values have their own boundaries and can still follow custom tags
or anchors. In all cases the usual checks for the field and value apply.

## Korean names

The same checks apply to a Korean label and its English equivalent.
Two-part names in the table also work without the space.

| Korean labels | How the value is judged |
| --- | --- |
| 비밀 번호, 비번, 암호, 패스워드 | Like `password`. Even a word starting with `/` or `~` is hidden after `:` or `=`. A path in ordinary prose stays readable. |
| 패스코드, 핀 번호, 핀 코드, PIN 번호, PIN 코드 | Like `passcode` or `pin`. Short values count, paths stay. |
| API 키, 개인 키, 액세스 키, 인증 키 | Like `api_key`, `private_key`, `access_key` and `auth_key`. A simple word is enough. |
| 키, 비밀 키, 시크릿, 시크릿 키, 자격 증명 | Like `key`, `secret` or `credentials`. The value must look like a secret. A readable name such as `키: "request-12"` stays. |
| 로그인 코드, 인증 번호, 인증 코드, 보안 코드, 일회용 번호, 일회용 코드, OTP, OTP 번호, OTP 코드 | Like a sign-in code. At least four characters including a digit. |

A label can take 은, 는, 이 or 가. A bare 키 does not match the end of
스키 or 쿠키. In both languages a two-word name after a quoted value
indicates another field when it names a secret, ends in ID or introduces a
quoted value. For example, `회원 ID: kim` starts a field. In
`token: "access" 오류 code: 401`, the quoted word stays readable.

Some differences are deliberate. 확인 코드 and 확인번호 can be booking
details, and 승인번호 can describe a payment. 토큰 can count model tokens,
so it needs a secret-looking value. The Korean label rule leaves Hangul
values alone and allows a Korean suffix after an ASCII value. These rules
do not translate names in other languages.
