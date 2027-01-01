// SPDX-License-Identifier: AGPL-3.0-only
use crate::cache::load;
use crate::catalog::{Kind, Model};
use crate::{DIMS, Error};
use ort::{session::Session, value::Tensor};
use psys_cognition::mind::ports::{PortError, Use};
use psys_outlets::Cancel;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokenizers::{Tokenizer, TruncationParams};

pub(crate) struct Engine {
    pub model: &'static Model,
    tokenizer: Tokenizer,
    session: Mutex<Session>,
}

pub(crate) enum Input {
    Text(Use),
    Pair(String),
}

fn init(e: impl std::fmt::Display) -> Error {
    Error::Init(e.to_string())
}

fn check(cancel: &Cancel) -> Result<(), PortError> {
    if cancel.is_cancelled() {
        return Err(PortError("inference cancelled".into()));
    }
    Ok(())
}

impl Engine {
    pub fn open(cache: &Path, model: &'static Model) -> Result<Arc<Self>, Error> {
        let mut tokenizer = Tokenizer::from_bytes(load(cache, model.tokenizer)?).map_err(init)?;
        tokenizer.with_padding(None);
        tokenizer
            .with_truncation(Some(TruncationParams {
                max_length: match model.kind {
                    Kind::Mean => 256,
                    Kind::Cls | Kind::E5 | Kind::Judge => 512,
                },
                ..Default::default()
            }))
            .map_err(init)?;
        let session = Session::builder()
            .map_err(init)?
            .with_intra_threads(2)
            .map_err(init)?
            .commit_from_memory(&load(cache, model.weights)?)
            .map_err(init)?;
        Ok(Arc::new(Self {
            model,
            tokenizer,
            session: Mutex::new(session),
        }))
    }

    // A dropped future can leave at most one row running. Do not require
    // a specific executor or hold a session lock across an await.
    pub async fn run(
        self: &Arc<Self>,
        input: Input,
        texts: &[String],
        cancel: &Cancel,
    ) -> Result<Vec<Vec<f32>>, PortError> {
        check(cancel)?;
        let input = Arc::new(input);
        let mut result = Vec::with_capacity(texts.len());
        for text in texts {
            let engine = Arc::clone(self);
            let input = Arc::clone(&input);
            let text = text.clone();
            let stop = cancel.clone();
            let row = blocking::unblock(move || {
                check(&stop)?;
                let mut session = engine
                    .session
                    .lock()
                    .map_err(|_| PortError("session unavailable".into()))?;
                check(&stop)?;
                engine.infer(&mut session, &input, &text)
            })
            .await?;
            check(cancel)?;
            result.push(row);
        }
        Ok(result)
    }

    fn infer(
        &self,
        session: &mut Session,
        input: &Input,
        text: &str,
    ) -> Result<Vec<f32>, PortError> {
        let encoded = match input {
            Input::Pair(question) => self.tokenizer.encode_fast((question.as_str(), text), true),
            Input::Text(Use::Asked) if self.model.kind == Kind::Cls => self.tokenizer.encode_fast(
                format!("Represent this sentence for searching relevant passages: {text}"),
                true,
            ),
            Input::Text(purpose) if self.model.kind == Kind::E5 => {
                let prefix = match purpose {
                    Use::Asked => "query: ",
                    Use::Stored => "passage: ",
                };
                self.tokenizer.encode_fast(format!("{prefix}{text}"), true)
            }
            Input::Text(Use::Stored | Use::Asked) => self.tokenizer.encode_fast(text, true),
        }
        .map_err(|_| PortError("tokenization failed".into()))?;
        let len = encoded.len();
        let mut inputs = Vec::new();
        for inlet in session.inputs() {
            let data = match inlet.name() {
                "input_ids" => encoded.get_ids(),
                "attention_mask" => encoded.get_attention_mask(),
                "token_type_ids" => encoded.get_type_ids(),
                _ => return Err(PortError("unexpected model input".into())),
            };
            let values: Vec<i64> = data.iter().copied().map(i64::from).collect();
            let tensor = Tensor::from_array(([1, len], values)).map_err(runtime)?;
            inputs.push((inlet.name().to_owned(), tensor));
        }
        let outputs = session.run(inputs).map_err(runtime)?;
        let (_, values) = outputs[0].try_extract_tensor::<f32>().map_err(runtime)?;
        pool(self.model.kind, values, len)
    }
}

fn runtime(e: ort::Error) -> PortError {
    PortError(e.to_string())
}

// Each run has one unpadded sequence. A sum and a mean have the same
// direction after normalization.
fn pool(kind: Kind, values: &[f32], tokens: usize) -> Result<Vec<f32>, PortError> {
    let invalid = || PortError("invalid model output".into());
    if kind == Kind::Judge {
        return match values {
            [score] if score.is_finite() => Ok(vec![*score]),
            _ => Err(invalid()),
        };
    }
    if values.len() != tokens * DIMS {
        return Err(invalid());
    }
    let mut rows = values.as_chunks::<DIMS>().0.iter();
    let mut vector = rows.next().ok_or_else(invalid)?.to_vec();
    if matches!(kind, Kind::Mean | Kind::E5) {
        for row in rows {
            for (sum, x) in vector.iter_mut().zip(row) {
                *sum += x;
            }
        }
    }
    let norm = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
    if !norm.is_finite() || norm <= 0.0 {
        return Err(invalid());
    }
    for x in &mut vector {
        *x /= norm;
    }
    Ok(vector)
}
