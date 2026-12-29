// SPDX-License-Identifier: AGPL-3.0-only
//! The last typed boundary before a model adapter sees a request.
use psyche_types::judgment::{JudgmentQuestion, Primitive};
use psyche_types::{Affinity, Answer, Block, Json, ModelError, Request, Role, Wire};

mod reasoning;
mod schema;

pub(crate) struct Privacy<'a>(pub &'a [String]);

pub(crate) const PROTECTED_FIELD: &str = "A protected model field could not be sent safely.";

fn blocked() -> ModelError {
    ModelError::Fatal(PROTECTED_FIELD.into())
}

impl Privacy<'_> {
    /// Compile the shared masking patterns before the first timed judgment.
    /// No user input or provider call is needed to initialize them.
    pub(crate) fn prepare() {
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            let _ = Privacy(&[]).text("");
        });
    }

    /// Screen the full batch before the first send. Options identify answers
    /// by position and image references identify existing objects, so neither
    /// can be rewritten. The runner has already validated a single scope.
    pub(crate) fn judgments(&self, questions: &mut [JudgmentQuestion]) -> Result<(), ModelError> {
        let Some(first) = questions.first() else {
            return Ok(());
        };
        let scope = &first.scope;
        self.exact(scope.owner.product())?;
        self.exact(scope.owner.person())?;
        self.exact(scope.owner.agent())?;
        self.exact(&scope.model_path)?;
        self.exact(&scope.visibility_scope)?;
        for question in &mut *questions {
            question.prompt = self.text(&question.prompt)?;
            let fields = match &question.primitive {
                Primitive::Choice { options } => options,
                Primitive::Box { images } => images,
                Primitive::Score { .. } | Primitive::Noul => continue,
            };
            self.exact_sequence(std::iter::once(&question.prompt).chain(fields))?;
        }
        self.exact_sequence(questions.iter().map(|q| &q.prompt))
    }

    // Check adjacent fields as well. An unrelated third field can hide
    // the word boundary that identifies a number across the first two.
    fn exact_sequence<'a>(
        &self,
        fields: impl Iterator<Item = &'a String>,
    ) -> Result<(), ModelError> {
        let mut previous = None;
        let mut joined = String::new();
        for field in fields {
            self.exact(field)?;
            if let Some(left) = previous {
                self.exact(&format!("{left}{field}"))?;
            }
            previous = Some(field);
            joined.push_str(field);
        }
        self.exact(&joined)
    }

    /// Only free text can change. Routing, call targets, schemas and signed
    /// items must keep their original bytes or the whole attempt must stop.
    pub(crate) fn wire(
        &self,
        request: &mut Request,
        encode: impl FnOnce(&Request) -> Result<Wire, ModelError>,
    ) -> Result<Wire, ModelError> {
        self.exact(&request.model)?;
        self.exact(&request.effort)?;
        self.exact(&request.lane.0)?;
        match &request.affinity {
            Affinity::Lane(lane) => self.exact(&lane.0)?,
            Affinity::Session(key) => {
                self.exact(key.owner.product())?;
                self.exact(key.owner.person())?;
                self.exact(key.owner.agent())?;
                self.exact(&key.name)?;
            }
        }
        if let Some(thinking) = &request.thinking {
            self.json(thinking)?;
        }
        if let Some(shape) = &request.shape {
            self.exact(&shape.name)?;
            self.schema(&shape.schema)?;
        }
        for tool in &mut request.tools {
            self.exact(&tool.name)?;
            self.schema(&tool.schema)?;
            tool.about = self.text(&tool.about)?;
        }
        let instructions = &mut request.instructions;
        instructions.fixed = self.text(&instructions.fixed)?;
        instructions.session = self.text(&instructions.session)?;
        if !instructions.fixed.is_empty() && !instructions.session.is_empty() {
            self.exact(&format!(
                "{}\n\n{}",
                instructions.fixed, instructions.session
            ))?;
        }
        for message in &mut request.messages {
            if message.role == Role::User {
                self.text_blocks(&mut message.blocks, |s| {
                    Ok(psyche_record::mask_input(s, self.0))
                })?;
                self.fields(&mut message.blocks, self, false)?;
            } else {
                self.protect(&mut message.blocks)?;
            }
        }
        encode(request).map_err(|error| self.error(error))
    }

    pub(crate) fn protect(&self, blocks: &mut Vec<Block>) -> Result<(), ModelError> {
        self.text_blocks(blocks, |s| self.text(s))?;
        self.fields(blocks, self, false)
    }

    /// Protect new text as a whole before the journal checks each block.
    /// Its existing policy handles configured literals in calls and IDs.
    pub(crate) fn received(&self, blocks: &mut Vec<Block>) -> Result<(), ModelError> {
        self.text_blocks(blocks, |s| self.text(s))?;
        Privacy(&[]).fields(blocks, self, true)
    }

    fn fields(
        &self,
        blocks: &mut Vec<Block>,
        configured: &Privacy<'_>,
        recording: bool,
    ) -> Result<(), ModelError> {
        let mut omit = Vec::new();
        for (index, block) in blocks.iter_mut().enumerate() {
            match block {
                Block::Text(_) => {}
                Block::Result { id, text, .. } => {
                    self.exact(id)?;
                    *text = self.text(text)?;
                }
                Block::Call {
                    id,
                    item_id,
                    tool,
                    args,
                } => {
                    self.exact(id)?;
                    if let Some(item) = item_id {
                        self.exact(item)?;
                    }
                    self.exact(tool)?;
                    self.json(args)?;
                }
                Block::Opaque {
                    model,
                    provider,
                    raw,
                } => {
                    self.exact(model)?;
                    self.exact(provider)?;
                    if configured.opaque(provider, raw, recording)? {
                        omit.push(index);
                    }
                }
                Block::Image { mime, base64 } => {
                    self.exact(mime)?;
                    configured.literal(base64)?;
                }
            }
        }
        for index in omit.into_iter().rev() {
            blocks.remove(index);
        }
        // A result belongs to exactly one call. If separate slots together
        // reveal a value, rewriting or merging those slots is unsafe.
        if blocks.len() > 1 && blocks.iter().any(|b| matches!(b, Block::Result { .. })) {
            let joined: String = blocks
                .iter()
                .filter_map(|block| match block {
                    Block::Text(text) | Block::Result { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            self.exact(&joined)?;
        }
        // A signature or call can separate two visible fragments. Joining
        // them for display must not reveal a value we missed in isolation.
        if blocks.len() > 1 || matches!(blocks.first(), Some(Block::Opaque { .. })) {
            configured.exact(&crate::live::visible(blocks, String::new()))?;
        }
        Ok(())
    }

    fn journal_block(&self, block: Block) -> Result<Block, ModelError> {
        let answer = Answer {
            blocks: vec![block],
            end: None,
            native_stop: None,
        };
        psyche_record::mask_answer(&answer, self.0)
            .and_then(|(mut answer, _)| answer.blocks.pop())
            .ok_or_else(blocked)
    }

    pub(crate) fn text(&self, text: &str) -> Result<String, ModelError> {
        match self.journal_block(Block::Text(text.into()))? {
            Block::Text(text) => Ok(text),
            _ => Err(blocked()),
        }
    }

    fn exact(&self, text: &str) -> Result<(), ModelError> {
        (self.text(text)? == text).then_some(()).ok_or_else(blocked)
    }

    fn journal_item(&self, raw: &Json, provider: &str) -> Result<Json, ModelError> {
        match self.journal_block(Block::Opaque {
            model: String::new(),
            provider: provider.into(),
            raw: raw.clone(),
        })? {
            Block::Opaque { raw, .. } => Ok(raw),
            _ => Err(blocked()),
        }
    }

    fn literals(&self, raw: &Json) -> Result<(), ModelError> {
        if !self.0.is_empty() {
            // Without a provider the journal checks literals and escapes
            // in source order without rewriting any provider fields.
            self.journal_item(raw, "")?;
        }
        Ok(())
    }

    fn json(&self, json: &Json) -> Result<(), ModelError> {
        let raw = &json.0;
        serde_json::from_str::<&serde_json::value::RawValue>(raw).map_err(|_| blocked())?;
        self.exact(raw)?;
        // Walk strings in source order so duplicate keys cannot hide
        // escaped values or a misplaced carrier in either spelling.
        if raw.contains('\\') || raw.contains(reasoning::MARKER) {
            self.strings(raw)?;
        }
        Ok(())
    }

    fn strings(&self, mut rest: &str) -> Result<usize, ModelError> {
        let mut keys = 0;
        while let Some(start) = rest.find('"') {
            let mut token =
                serde_json::Deserializer::from_str(&rest[start..]).into_iter::<String>();
            let value = token.next().ok_or_else(blocked)?.map_err(|_| blocked())?;
            // A carrier outside its typed slot cannot bypass the envelope
            // check by escaping the prefix in the original JSON.
            if reasoning::envelope(&value).is_some() {
                return Err(blocked());
            }
            self.exact(&value)?;
            rest = &rest[start + token.byte_offset()..];
            keys += usize::from(rest.trim_start().starts_with(':'));
        }
        Ok(keys)
    }

    /// Provider blocks need not coincide with token boundaries. Only merge
    /// adjacent text when masking the whole run changes it. Never combine
    /// distinct tool results or move text past a call or signed item.
    fn text_blocks(
        &self,
        blocks: &mut Vec<Block>,
        mask: impl Fn(&str) -> Result<String, ModelError>,
    ) -> Result<(), ModelError> {
        let mut start = 0;
        while start < blocks.len() {
            if !matches!(blocks[start], Block::Text(_)) {
                start += 1;
                continue;
            }
            let mut end = start;
            let mut joined = String::new();
            while let Some(Block::Text(text)) = blocks.get(end) {
                joined.push_str(text);
                end += 1;
            }
            let masked = mask(&joined)?;
            if masked != joined {
                blocks.splice(start..end, [Block::Text(masked)]);
                start += 1;
            } else {
                if end > start + 1 {
                    for block in &mut blocks[start..end] {
                        if let Block::Text(text) = block {
                            *text = mask(text)?;
                        }
                    }
                }
                start = end;
            }
        }
        Ok(())
    }

    pub(crate) fn error(&self, error: ModelError) -> ModelError {
        let safe = |reason: String| self.text(&reason).unwrap_or_else(|_| "Model error.".into());
        match error {
            ModelError::Fatal(reason) => ModelError::Fatal(safe(reason)),
            ModelError::Refused(reason) => ModelError::Refused(safe(reason)),
            other => other,
        }
    }
}
