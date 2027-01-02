# [Berths · P1] Keep a fair waiting list

- **ID:** `berths/waiting-list` (모듈 메커니즘)
- **대담 상태:** 대담 필요 (`needed`)
- **코드 상태:** 구현 전 (`planned`)
- **우선순위:** P1 공개 전
- **마일스톤:** 2.0.0 · Winter (`winter`)
- **대상 저장소:** `example/harbor`
- **관련 ADR:** -
- **외부 레퍼런스:** -
- **연결 이슈:** 없음 (신규 발행 필요)

> [!WARNING]
> **대담 필요:** 이 항목은 아직 소유자와 합의되지 않은 결정(또는 열린 확인 게이트)이 남아 있습니다. 코드 구현 전에 소유자와 대담을 먼저 끝내세요.

## 장면 (Why)

A full quay keeps requests in order and offers a freed berth to the first boat that fits.

## 현재 갭

Requests live in a paper book.

## 반드시 살릴 핵심 (Must Keep)

- Keep arrival order
- Skip a boat that does not fit

## 겉핥기 판정 기준 (Not Enough — 하나라도 해당되면 실패)

- ❌ First reply wins
- ❌ Order kept only in memory

## 작업 범위 (Scope)

- **살아있는 코드 (여기만 수정):** `crates/berths`, `apps/desk`
- **무시할 구코드·문서 (기준 삼지 말 것):** 없음

## 연결된 설계 결정

- **[확인 필요] [2026-02-01] Who may skip the list:** Decide if a rescue boat goes first.

## 코딩 전 필수 관문 (Pre-Code Gate)

1. 코드를 쓰기 전에, 위 근거·ADR의 각 메커니즘이 `살아있는 코드`의 어느 타입·함수·아웃렛에 1:1 대응하는지 표로 먼저 정리하라.
2. `겉핥기 판정 기준 (Not Enough)`의 모든 항목을 어떻게 구조적으로 피하는지 한 줄씩 답하라.
3. 아래 `Done when`의 각 `(test)` 항목을 먼저 실패하는 테스트(red)로 세운 뒤 구현하라.

## Done when

- [ ] A freed berth goes to the first fitting boat (test)
- [ ] A restart keeps the order (test)
- [ ] The rules of the list hang at the desk (file)
