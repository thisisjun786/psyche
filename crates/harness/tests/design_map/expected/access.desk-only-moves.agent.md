# [Access · P2] Only the desk moves a boat

- **ID:** `access/desk-only-moves` (횡단 원칙)
- **대담 상태:** 대담 완료 (`aligned`)
- **코드 상태:** 검증됨 (`verified`)
- **우선순위:** P2 확장
- **마일스톤:** Someday
- **대상 저장소:** `example/harbor`
- **관련 ADR:** ADR 0001
- **외부 레퍼런스:** -
- **연결 이슈:** #7, #12
- **검증 커밋:** `0123abc` (2026-03-04) — cargo test -p berths: 12 passed

## 장면 (Why)

A skipper can ask for a move. The desk alone records it.

## 반드시 살릴 핵심 (Must Keep)

- Record who approved a move
- Keep refused requests

## 겉핥기 판정 기준 (Not Enough — 하나라도 해당되면 실패)

- ❌ A shared password
- ❌ A log without names

## 작업 범위 (Scope)

- **살아있는 코드 (여기만 수정):** `docs`
- **무시할 구코드·문서 (기준 삼지 말 것):** 없음

## 코딩 전 필수 관문 (Pre-Code Gate)

1. 코드를 쓰기 전에, 위 근거·ADR의 각 메커니즘이 `살아있는 코드`의 어느 타입·함수·아웃렛에 1:1 대응하는지 표로 먼저 정리하라.
2. `겉핥기 판정 기준 (Not Enough)`의 모든 항목을 어떻게 구조적으로 피하는지 한 줄씩 답하라.
3. 아래 `Done when`의 각 `(test)` 항목을 먼저 실패하는 테스트(red)로 세운 뒤 구현하라.

## Done when

- [ ] A skipper request changes no berth (test)
- [ ] Desk roles are reviewed yearly (check)
