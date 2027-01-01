//! Fixed text of the existing map format. Briefs and summaries stay in the
//! map's human-facing language, so files written before the move keep matching.

pub const MECHANISM: &str = "모듈 메커니즘";
pub const PILLAR: &str = "횡단 원칙";
pub const P0: &str = "P0 지금 필수";
pub const P1: &str = "P1 공개 전";
pub const P2: &str = "P2 확장";
pub const SHALLOW: &str = "겉핥기";
pub const IN_PROGRESS: &str = "구현 중";
pub const PLANNED: &str = "구현 전";
pub const VERIFIED: &str = "검증됨";
pub const NEEDED: &str = "대담 필요";
pub const ALIGNED: &str = "대담 완료";
pub const GATE: &str = "확인 필요";
pub const CHANGED: &str = "바뀐 결정";
pub const DECIDED: &str = "정한 것";

pub const DIALOGUE: &str = "대담 상태";
pub const CODE_STATUS: &str = "코드 상태";
pub const PRIORITY: &str = "우선순위";
pub const MILESTONE: &str = "마일스톤";
pub const TARGET: &str = "대상 저장소";
pub const ADRS: &str = "관련 ADR";
pub const REFS: &str = "외부 레퍼런스";
pub const ISSUES: &str = "연결 이슈";
pub const NO_ISSUE: &str = "없음 (신규 발행 필요)";
pub const PROOF: &str = "검증 커밋";
pub const WARNING: &str = "> **대담 필요:** 이 항목은 아직 소유자와 합의되지 않은 결정(또는 열린 확인 게이트)이 남아 있습니다. 코드 구현 전에 소유자와 대담을 먼저 끝내세요.";
pub const SCENE: &str = "## 장면 (Why)";
pub const GAP: &str = "## 현재 갭";
pub const MUST_KEEP: &str = "## 반드시 살릴 핵심 (Must Keep)";
pub const NOT_ENOUGH: &str = "## 겉핥기 판정 기준 (Not Enough — 하나라도 해당되면 실패)";
pub const SCOPE: &str = "## 작업 범위 (Scope)";
pub const LIVE: &str = "살아있는 코드 (여기만 수정)";
pub const IGNORE: &str = "무시할 구코드·문서 (기준 삼지 말 것)";
pub const NONE: &str = "없음";
pub const DECISIONS: &str = "## 연결된 설계 결정";
pub const EVIDENCE: &str = "## 필독 원본 레퍼런스 (코드 대조 근거)";
pub const READ_EVIDENCE: &str =
    "구현 전 아래 원본 코드와 대조 결과를 반드시 읽고 1:1 매핑 설계를 먼저 제시하라.";
pub const FINDING: &str = "확인된 동작";
pub const TAKEAWAY: &str = "배울 점";
pub const AVOID: &str = "피할 점";
pub const QUESTION: &str = "주의 질문";
pub const LIMIT: &str = "한계";
pub const SOURCE: &str = "원본 코드";
pub const PRE_CODE: [&str; 5] = [
    "## 코딩 전 필수 관문 (Pre-Code Gate)",
    "",
    "1. 코드를 쓰기 전에, 위 근거·ADR의 각 메커니즘이 `살아있는 코드`의 어느 타입·함수·아웃렛에 1:1 대응하는지 표로 먼저 정리하라.",
    "2. `겉핥기 판정 기준 (Not Enough)`의 모든 항목을 어떻게 구조적으로 피하는지 한 줄씩 답하라.",
    "3. 아래 `Done when`의 각 `(test)` 항목을 먼저 실패하는 테스트(red)로 세운 뒤 구현하라.",
];
