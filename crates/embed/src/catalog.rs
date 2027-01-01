// SPDX-License-Identifier: AGPL-3.0-only
use crate::Error;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Cls,
    Mean,
    /// Averages like `Mean`, and was trained with a word before each text that
    /// says whether it asks or answers.
    E5,
    Judge,
}

pub(crate) struct Model {
    pub id: &'static str,
    pub revision: &'static str,
    pub kind: Kind,
    /// Whether it was trained on English alone.
    pub english: bool,
    pub tokenizer: &'static str,
    pub weights: &'static str,
    /// Where the repository keeps the weights.
    pub file: &'static str,
    /// See `Embed::floor` and `Rerank::floor`. Measured with greetings and small
    /// talk against stored notes on other matters, and with questions about
    /// those notes. For a judge, no related pair of that set was below it.
    pub floor: Option<f32>,
}

impl Model {
    /// Whether it knows the script of the query and of every document.
    pub fn reads(&self, query: &str, documents: &[String]) -> bool {
        !self.english || !foreign(query) && !documents.iter().any(|text| foreign(text))
    }
}

/// Whether a text has a letter that English and its names do not use, such as
/// one of Hangul. Accents, signs and emoji are fine.
fn foreign(text: &str) -> bool {
    let latin = |c| matches!(c, '\0'..='\u{24f}' | '\u{1e00}'..='\u{1eff}');
    text.chars().any(|c| c.is_alphabetic() && !latin(c))
}

const ONNX: &str = "onnx/model.onnx";
const BERT: &str = "d241a60d5e8f04cc1b2b3e9ef7a4921b27bf526d9f6050ab90f9267a1f9e5c66";
const MINI: &str = "be50c3628f2bf5bb5e3a7f17b1f74611b2561a3a27eeab05e5aa30f411572037";

const MODELS: &[Model] = &[
    Model {
        id: "exp-models/dragonkue-KoEn-E5-Tiny",
        revision: "292c09c78c71a3f00ed56ee0d1ed9f0d39182fc9",
        kind: Kind::E5,
        english: false,
        tokenizer: "a6dd38d692ac1caa6d5dbc195d92f1f978b5c74ec60e02ed15fdf04404742fe3",
        weights: "d463c9b1c29f3202d510e2836265d60f9e6e6dd518c5930ba865700646489bd4",
        // The publisher's only int8 export. ONNX Runtime also runs it on x86-64.
        file: "onnx/model_qint8_arm64.onnx",
        floor: Some(0.35),
    },
    Model {
        id: "BAAI/bge-small-en-v1.5",
        revision: "5c38ec7c405ec4b44b94cc5a9bb96e735b38267a",
        kind: Kind::Cls,
        english: true,
        tokenizer: BERT,
        weights: "828e1496d7fabb79cfa4dcd84fa38625c0d3d21da474a00f08db0f559940cf35",
        file: ONNX,
        floor: Some(0.55),
    },
    Model {
        id: "sentence-transformers/all-MiniLM-L6-v2",
        revision: "1110a243fdf4706b3f48f1d95db1a4f5529b4d41",
        kind: Kind::Mean,
        english: true,
        tokenizer: MINI,
        weights: "6fd5d72fe4589f189f8ebc006442dbb529bb7ce38f8082112682524616046452",
        file: ONNX,
        floor: Some(0.25),
    },
    Model {
        id: "sentence-transformers/all-MiniLM-L12-v2",
        revision: "a50ef00143b4d5391434df20ae11632588ac25be",
        kind: Kind::Mean,
        english: true,
        tokenizer: MINI,
        weights: "84c56795d395593cbee215e2d635a8f0ad3199ae99f99299c44cf1eaecff3ad4",
        file: ONNX,
        floor: None,
    },
    Model {
        id: "hindsight-ai/hs-rerank-1",
        revision: "6bc7caf42bfcd5873ed76309cd0785cb1f550f51",
        kind: Kind::Judge,
        english: false,
        tokenizer: "609d8f4c067cd3950f88594c5a802616cea245823836ef5848ee4fc40aab5b6f",
        weights: "c866580692c6bf274b11ca622db4329f4cbfd6f08f96af964badc31d748ef243",
        file: ONNX,
        floor: Some(-10.0),
    },
    Model {
        id: "cross-encoder/ms-marco-MiniLM-L6-v2",
        revision: "233902d25c440f23af6f7d6e94d2946bac0bee0a",
        kind: Kind::Judge,
        english: true,
        tokenizer: BERT,
        weights: "5d3e70fd0c9ff14b9b5169a51e957b7a9c74897afd0a35ce4bd318150c1d4d4a",
        file: ONNX,
        floor: Some(-11.0),
    },
];

pub(crate) fn lookup(id: &str) -> Result<&'static Model, Error> {
    MODELS.iter().find(|m| m.id == id).ok_or(Error::Model)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_letters_of_another_script_are_foreign() {
        for text in ["Where is Zoë's café? 🍊 5 µm, 100 €", ""] {
            assert!(!foreign(text), "{text}");
        }
        for text in ["고양이", "the 고양이 sleeps", "ねこ", "кот", "猫"] {
            assert!(foreign(text), "{text}");
        }
    }

    #[test]
    fn an_english_judge_reads_no_korean_question_or_document() {
        let judge = lookup(crate::PREVIOUS_JUDGE).unwrap();
        let english = ["The spare keys are in the drawer.".to_owned()];
        let mixed = [english[0].clone(), "열쇠는 서랍에 있다.".into()];
        assert!(judge.reads("Where are the keys?", &english));
        assert!(!judge.reads("열쇠는 어디에 있어?", &english));
        assert!(!judge.reads("Where are the keys?", &mixed));
        let every = lookup(crate::DEFAULT_JUDGE).unwrap();
        assert!(every.reads("열쇠는 어디에 있어?", &mixed));
        assert!(every.reads("열쇠는 어디에 있어?", &english));
    }
}
