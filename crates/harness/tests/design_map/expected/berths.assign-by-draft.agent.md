# [Berths · P0] Assign a berth by draft | depth

- **ID:** `berths/assign-by-draft` (모듈 메커니즘)
- **대담 상태:** 대담 완료 (`aligned`)
- **코드 상태:** 겉핥기 (`shallow`)
- **우선순위:** P0 지금 필수
- **마일스톤:** 1.0.0 · Opening day (`opening`) — First season | one quay
- **대상 저장소:** `example/harbor`
- **관련 ADR:** ADR 0002
- **외부 레퍼런스:** Tide office
- **연결 이슈:** 없음 (신규 발행 필요)

## 장면 (Why)

A skipper asks for a berth. The desk offers only berths deep enough at the lowest tide of the stay.

## 현재 갭

Depth | tide is checked at arrival only.

## 반드시 살릴 핵심 (Must Keep)

- Compare draft with the lowest tide of the whole stay
- Refuse a stay without tide data

## 겉핥기 판정 기준 (Not Enough — 하나라도 해당되면 실패)

- ❌ Checking the depth at arrival only
- ❌ A warning in place of a refusal

## 작업 범위 (Scope)

- **살아있는 코드 (여기만 수정):** `crates/berths/`
- **무시할 구코드·문서 (기준 삼지 말 것):** `old/berths`

## 연결된 설계 결정

- **Whole stay:** Depth is checked for every hour of the stay.
- **[2026-02-10] Check the whole stay:** Depth is checked at the lowest tide.

## 필독 원본 레퍼런스 (코드 대조 근거)

구현 전 아래 원본 코드와 대조 결과를 반드시 읽고 1:1 매핑 설계를 먼저 제시하라.

### `tide-tables` (Tide office · code · 2026-01-20)
- **확인된 동작:** Tables give one level per hour.
- **배울 점:** Use the hourly minimum.
- **피할 점:** Interpolating across a gap.
- **주의 질문:** Who corrects a table?
- **한계:** One harbour was compared.
- **원본 코드:** https://example.org/tides

## 코딩 전 필수 관문 (Pre-Code Gate)

1. 코드를 쓰기 전에, 위 근거·ADR의 각 메커니즘이 `살아있는 코드`의 어느 타입·함수·아웃렛에 1:1 대응하는지 표로 먼저 정리하라.
2. `겉핥기 판정 기준 (Not Enough)`의 모든 항목을 어떻게 구조적으로 피하는지 한 줄씩 답하라.
3. 아래 `Done when`의 각 `(test)` 항목을 먼저 실패하는 테스트(red)로 세운 뒤 구현하라.

## Done when

- [ ] A stay across low tide refuses a shallow berth (test)
- [ ] Missing tide data refuses the stay (test)
