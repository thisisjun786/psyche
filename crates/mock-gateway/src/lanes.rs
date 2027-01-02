//! Answers for embedding, reranking, decision and image requests. Each one
//! follows the provider's published form, chosen by the request itself.

use base64::{Engine, prelude::BASE64_STANDARD};
use serde_json::{Map, Value, json};

use crate::{Reply, Request, err_reply};

fn ok(body: &Value) -> Reply {
    Reply::Headed(
        200,
        vec![("x-request-id".into(), "req-mock".into())],
        body.to_string(),
    )
}

fn texts(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

/// Vectors for Cohere (`/v2/embed`) and Gemini (`:batchEmbedContents`). The
/// `/embeddings` path of the other providers belongs to
/// [`MockGateway::embeddings_asked`](crate::MockGateway::embeddings_asked).
pub fn vectors(request: &Request, vector: impl Fn(&str) -> Vec<f32>) -> Reply {
    if request.path.ends_with("/v2/embed") {
        let rows: Vec<_> = texts(&request.body["texts"])
            .into_iter()
            .map(vector)
            .collect();
        let tokens = rows.len() * 3;
        return ok(&json!({
            "id":"embed-mock","embeddings":{"float":rows},
            "meta":{"billed_units":{"input_tokens":tokens}},
        }));
    }
    let rows: Vec<_> = request.body["requests"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| {
            let text = &row["content"]["parts"][0]["text"];
            json!({ "values": vector(text.as_str().unwrap_or_default()) })
        })
        .collect();
    ok(&json!({ "embeddings": rows }))
}

/// A ranking for Cohere (`/v2/rerank`) and Voyage (`/v1/rerank`), best first.
pub fn ranking(request: &Request, score: impl Fn(&str) -> f64) -> Reply {
    let mut rows: Vec<_> = texts(&request.body["documents"])
        .into_iter()
        .enumerate()
        .map(|(at, text)| (at, score(text)))
        .collect();
    rows.sort_by(|a, b| b.1.total_cmp(&a.1));
    let cohere = request.path.ends_with("/v2/rerank");
    let top = &request.body[if cohere { "top_n" } else { "top_k" }];
    rows.truncate(top.as_u64().map_or(usize::MAX, |top| top as usize));
    let rows: Vec<_> = rows
        .into_iter()
        .map(|(at, score)| json!({"index":at,"relevance_score":score}))
        .collect();
    ok(&if cohere {
        json!({"id":"rerank-mock","results":rows,"meta":{"billed_units":{"search_units":1}}})
    } else {
        json!({
            "object":"list","data":rows,"model":request.body["model"],
            "usage":{"total_tokens":26},
        })
    })
}

/// Decisions in the form of the request, System One or OpenAI. `shares` gets a
/// question's instructions and its number of outcomes, two for yes or no with
/// yes first. No shares means that the provider declines the question.
pub fn decisions(
    request: &Request,
    model: &str,
    shares: impl Fn(&str, usize) -> Option<Vec<f64>>,
) -> Reply {
    let mut questions = request.body["questions"].clone();
    let state = [&request.body["state"], &request.body["input"]];
    let state = state.iter().find_map(|state| state.as_str());
    each(&mut questions, |question| {
        write_out(question, state.unwrap_or_default());
    });
    if let Some(questions) = questions.as_array() {
        let answers: Vec<_> = questions
            .iter()
            .map(|question| openai(question, &shares))
            .collect();
        let tokens = json!({
            "input_tokens":40,"input_tokens_details":{"cached_tokens":10,"cache_write_tokens":0},
            "output_tokens":answers.len(),
        });
        return ok(&json!({"model":model,"answers":answers,"usage":tokens}));
    }
    let Some(questions) = questions.as_object() else {
        return err_reply(400, "questions are missing");
    };
    let answers: Map<_, _> = questions
        .iter()
        .map(|(name, question)| (name.clone(), system_one(question, &shares)))
        .collect();
    let usage = json!({"input_tokens":40,"output_tokens":answers.len(),"cost":0.000_021});
    ok(&json!({"model":model,"answers":answers,"usage":usage}))
}

fn each(questions: &mut Value, change: impl Fn(&mut Value)) {
    match questions {
        Value::Array(all) => all.iter_mut().for_each(change),
        Value::Object(all) => all.values_mut().for_each(change),
        _ => {}
    }
}

/// Put the inputs that a request gives once, as `<input_1>: "..."` lines of its
/// state, where a question names them. `shares` then sees the whole question.
fn write_out(question: &mut Value, state: &str) {
    let mut whole = instructions(question).to_owned();
    for (name, text) in state.lines().filter_map(|line| line.split_once(": ")) {
        if name.starts_with("<input_") {
            whole = whole.replace(name, text);
        }
    }
    question["instructions"] = whole.into();
}

fn instructions(question: &Value) -> &str {
    question["instructions"].as_str().unwrap_or_default()
}

fn best(shares: &[f64]) -> usize {
    let places = shares.iter().enumerate();
    places.max_by(|a, b| a.1.total_cmp(b.1)).map_or(0, |b| b.0)
}

fn mean(shares: &[f64]) -> f64 {
    let places = shares.iter().enumerate();
    places.map(|(at, share)| at as f64 * share).sum()
}

fn openai(question: &Value, shares: &impl Fn(&str, usize) -> Option<Vec<f64>>) -> Value {
    let (name, kind) = (&question["name"], question["type"].as_str());
    let rows = match kind {
        Some("choice") => &question["choices"],
        _ => &question["levels"],
    };
    let rows = rows.as_array().map(Vec::as_slice).unwrap_or_default();
    let Some(p) = shares(instructions(question), rows.len().max(2)) else {
        return json!({"type":"refusal","name":name});
    };
    match kind {
        Some("predicate") => json!({"type":"predicate","name":name,"probability":p[0]}),
        Some("choice") => {
            let each: Vec<_> = rows
                .iter()
                .zip(&p)
                .map(|(row, p)| json!({"value":row["value"],"probability":p}))
                .collect();
            json!({
                "type":"choice","name":name,"choice":rows[best(&p)]["value"],
                "probabilities":each,"confidence":0.5,
            })
        }
        _ => {
            let each: Vec<_> = rows
                .iter()
                .zip(&p)
                .enumerate()
                .map(|(at, (row, p))| json!({"value":at,"label":row["label"],"probability":p}))
                .collect();
            json!({
                "type":"score","name":name,"score":mean(&p),"probabilities":each,
                "confidence":0.5,
            })
        }
    }
}

fn system_one(question: &Value, shares: &impl Fn(&str, usize) -> Option<Vec<f64>>) -> Value {
    let criteria = &question["criteria"];
    let count = match criteria {
        Value::Object(options) => options.len(),
        Value::Array(levels) => levels.len(),
        _ => 2,
    };
    let Some(p) = shares(instructions(question), count) else {
        return json!({"type":"refusal"});
    };
    match criteria {
        Value::Object(options) => {
            let names: Vec<_> = options.keys().collect();
            let each: Map<_, _> = names
                .iter()
                .zip(&p)
                .map(|(name, p)| ((*name).clone(), json!(p)))
                .collect();
            json!({"type":"choice","choice":names[best(&p)],"confidence":0.5,"probabilities":each})
        }
        Value::Array(levels) => {
            let at = |at: usize| at.to_string();
            let each: Map<_, _> = p
                .iter()
                .enumerate()
                .map(|(n, p)| (at(n), json!(p)))
                .collect();
            let legend: Map<_, _> = levels
                .iter()
                .enumerate()
                .map(|(n, level)| (at(n), level.clone()))
                .collect();
            json!({
                "type":"score","score":mean(&p),"confidence":0.5,"legend":legend,
                "probabilities":each,
            })
        }
        _ if question["type"] == "box" => json!({
            "type":"box","box":{"top":0.0,"bottom":1.0,"left":0.0,"right":0.5},
            "confidence":p[0],
        }),
        _ => json!({"type":"noul","noul":p[0]}),
    }
}

/// Finished pictures for OpenAI (`/images/…`) and Gemini (`/interactions`).
pub fn pictures(request: &Request, files: &[Vec<u8>]) -> Reply {
    let files = files.iter().map(|file| BASE64_STANDARD.encode(file));
    if request.path.ends_with("/interactions") {
        let parts: Vec<_> = files
            .map(|data| json!({"type":"image","mime_type":"image/png","data":data}))
            .collect();
        return ok(&json!({
            "id":"interaction-mock","model":request.body["model"],
            "steps":[
                {"type":"thought","content":[{"type":"text","text":"Planning."}]},
                {"type":"model_output","content":parts},
            ],
            "usage":{"total_input_tokens":30,"total_output_tokens":1290},
        }));
    }
    let data: Vec<_> = files.map(|data| json!({ "b64_json": data })).collect();
    ok(&json!({
        "created":1,"data":data,"quality":request.body["quality"],
        "usage":{
            "input_tokens":50,"input_tokens_details":{"cached_tokens":0},
            "output_tokens":4160,"total_tokens":4210,
        },
    }))
}

/// A FLUX server for one job. It finishes after `questions` questions.
pub fn flux(questions: usize, file: Vec<u8>) -> impl FnMut(&Request) -> Reply + Send + 'static {
    let mut asked = 0;
    move |request| {
        let host = request.headers.get("host").cloned().unwrap_or_default();
        if request.method == "POST" {
            return ok(&json!({
                "id":"job-mock","polling_url":format!("http://{host}/v1/get_result?id=job-mock"),
                "cost":4,"input_mp":0,"output_mp":1.05,
            }));
        }
        if request.path.starts_with("/v1/get_result") {
            asked += 1;
            return ok(&if asked < questions {
                json!({"id":"job-mock","status":"Pending","result":null})
            } else {
                json!({
                    "id":"job-mock","status":"Ready","cost":4.5,
                    "result":{"sample":format!("http://{host}/delivery/picture.png")},
                })
            });
        }
        Reply::File("image/png".into(), file.clone())
    }
}

/// Stencil Cloud under every path that Psyche uses, with the refusals that a
/// client has to avoid. `shares` works as in [`decisions`] and `score` rates one
/// item for `/v1/spotlight`. Chat Completions streams the name of the model.
pub fn stencil(
    request: &Request,
    shares: impl Fn(&str, usize) -> Option<Vec<f64>>,
    score: impl Fn(&str) -> f64,
) -> Reply {
    let refuse = |status, kind: &str| {
        let error = json!({"error":{"type":kind,"message":"refused by the mock"}});
        Reply::Status(status, error.to_string())
    };
    let header = |name: &str| request.headers.get(name).map_or("", String::as_str);
    if header("user-agent").is_empty() {
        return Reply::Status(403, "error code: 1010".into());
    }
    if !header("authorization").starts_with("Bearer ") {
        return refuse(401, "authentication_error");
    }
    if !header("accept").contains("application/json") || header("x-stencil-client").is_empty() {
        return refuse(400, "invalid_request");
    }
    let body = &request.body;
    let model = body["model"].as_str().unwrap_or_default();
    match request.path.as_str() {
        "/v1/systemone" => {
            if request.headers.contains_key("typesafe-danger-zone-images") {
                return refuse(422, "unsupported_header");
            }
            let formats: &[&str] = match model {
                "jev-1.16.0" => &["png", "jpeg", "jpg"],
                "gemini-decision-2" => &["png", "jpeg", "jpg", "webp", "gif"],
                _ => return refuse(404, "model_not_found"),
            };
            let assets = body["assets"].as_object().into_iter().flatten();
            let mut kinds = assets.filter_map(|(_, asset)| asset["format"].as_str());
            let many = body["questions"].as_object().map_or(0, Map::len);
            if !kinds.all(|kind| formats.contains(&kind)) || model == "jev-1.16.0" && many > 32 {
                return refuse(422, "invalid_request");
            }
            decisions(request, model, shares)
        }
        "/v1/spotlight" => {
            let probe = body["questions"]["line"]["probe"].as_str();
            let model = match model {
                "whiskers-1.0.0" | "whiskers-latest" => "whiskers-1.0.0",
                _ => return refuse(404, "model_not_found"),
            };
            if probe.is_none_or(|probe| probe.is_empty() || probe != probe.trim_end()) {
                return refuse(422, "invalid_request");
            }
            let scores: Vec<_> = texts(&body["items"]).into_iter().map(score).collect();
            ok(&json!({
                "model":model,"answers":{"line":{"scores":scores}},"usage":{"input_tokens":31},
            }))
        }
        "/v1/search" => {
            let Some(objective) = body["objective"].as_str() else {
                return refuse(422, "invalid_request");
            };
            ok(&json!({"search_id":"search-mock","results":[{
                "url":"https://docs.example/page","title":"A page","publish_date":null,
                "excerpts":[format!("About **{objective}**.")],
            }]}))
        }
        "/v1/chat/completions" => Reply::Named(
            model.into(),
            vec![crate::Part::Text("Hello.".into())],
            Some(json!({"prompt_tokens":12,"completion_tokens":3})),
        ),
        _ => refuse(404, "not_found"),
    }
}

/// An OpenGateway answer for its Korean embedding model. It refuses what the
/// service refuses and a request that does not name its client. `vector` gets
/// each text with its prefix.
pub fn opengateway(request: &Request, vector: impl Fn(&str) -> [f32; 2]) -> Reply {
    let refused = |status, why: &str| {
        let body = json!({"error":{"message":why,"type":"invalid_request_error"}});
        Reply::Status(status, body.to_string())
    };
    let named = request.headers.get("user-agent");
    if !named.is_some_and(|client| client.starts_with("psyche/")) {
        return refused(403, "blocked");
    }
    let Some(dims @ (2048 | 4096)) = request.body["dimensions"].as_u64() else {
        return refused(400, "dimensions must be 2048 or 4096");
    };
    let rows = texts(&request.body["input"]).into_iter().enumerate();
    let mut rows: Vec<_> = rows
        .map(|(index, text)| {
            let mut row = vec![0.0; dims as usize];
            row[..2].copy_from_slice(&vector(text));
            json!({"object":"embedding","index":index,"embedding":row})
        })
        .collect();
    // The index counts, not the order.
    rows.reverse();
    ok(&json!({
        "object":"list","model":request.body["model"],"data":rows,
        "usage":{"prompt_tokens":3,"total_tokens":3},
    }))
}
