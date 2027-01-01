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

## Done when

- [ ] A skipper request changes no berth (test)
- [ ] Desk roles are reviewed yearly (check)
