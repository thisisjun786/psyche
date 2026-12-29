// SPDX-License-Identifier: AGPL-3.0-only
//! A model that supports everything, shared by the tests of the probe and the
//! adapter. It reaches no provider.
use psyche_model::capability::{Registration, Registry, Stale};
use psyche_outlets::{
    BoxFuture, Cancel,
    capability::{
        Answered, Capability, Lane, Output, RouteKey, RouteKind, Subject, Trial, Trouble,
    },
    image::{ImageRequest, Picture},
    judgment::{Judgment, Primitive},
};
use psyche_types::Json;
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

pub const MODEL: &str = "example-model";

pub type Warnings = Arc<Mutex<Vec<Stale>>>;

pub fn registry(folder: &Path) -> (Registry, Warnings) {
    let heard = Warnings::default();
    let sink = heard.clone();
    let registry = Registry::new(folder.to_owned(), move |stale| {
        sink.lock().unwrap().push(stale.clone());
    });
    (registry, heard)
}

pub fn route(lane: Lane) -> RouteKey {
    RouteKey {
        lane,
        route_kind: RouteKind::Cli,
        api_protocol: "example-protocol".into(),
        provider_or_endpoint: "example".into(),
        client_version: Some("1.0.0".into()),
        model_id: MODEL.into(),
    }
}

pub fn registration(route: RouteKey, options: Vec<Capability>) -> Registration {
    Registration {
        name: "main".into(),
        route,
        metadata: Some(r#"{"context":200000}"#.into()),
        options,
    }
}

/// Answers every trial the way a model that supports everything would.
#[derive(Default)]
pub struct Able {
    pub asked: AtomicUsize,
    pub down: AtomicBool,
}

impl Able {
    pub fn asked(&self) -> usize {
        self.asked.load(Ordering::Relaxed)
    }
}

/// Follows the request like a model would, reading colors from the inputs.
pub fn painted(request: &ImageRequest) -> Vec<u8> {
    let (red, blue, green) = ([255, 0, 0], [0, 0, 255], [0, 200, 0]);
    let paint = |x, y| match (&request.mask, request.references.len()) {
        (Some(mask), _) if mask.changes(x, y) => red,
        (Some(_), _) => blue,
        (None, 2) if x >= 512 => green,
        (None, 0) if request.base.is_some() && x < 512 => blue,
        _ => red,
    };
    let picture = Picture::paint(1024, 1024, paint).unwrap();
    picture.bytes().to_vec()
}

pub fn able(trial: &Trial) -> Output {
    match trial {
        Trial::Text(request) => {
            let thinks = request.effort != "none" && !request.effort.is_empty();
            Output::Text(Answered {
                text: if request.shape.is_some() {
                    r#"{"place":"Paris","bridges":37}"#.into()
                } else {
                    "391 blue yellow".into()
                },
                calls: request
                    .tools
                    .iter()
                    .map(|tool| (tool.name.clone(), Json(r#"{"code":"K7Q2"}"#.into())))
                    .collect(),
                thinking: thinks,
                thinking_tokens: Some(if thinks { 50 } else { 0 }),
                output_tokens: Some(if thinks { 55 } else { 5 }),
            })
        }
        Trial::Embed { dimensions, .. } => {
            let vector = |x: f32, y: f32| {
                let mut vector = vec![0.0; dimensions.unwrap_or(4)];
                (vector[0], vector[1]) = (x, y);
                vector
            };
            Output::Vectors(vec![vector(1.0, 0.0), vector(0.9, 0.1), vector(0.0, 1.0)])
        }
        Trial::Rerank { documents, top, .. } => {
            let mut ranking = vec![(1, 0.9), (0, 0.1)];
            ranking.extend((2..documents.len()).map(|at| (at, 0.0)));
            ranking.truncate(top.unwrap_or(documents.len()));
            Output::Ranking(ranking)
        }
        Trial::Decision { primitive, .. } => Output::Decision(match primitive {
            Primitive::Noul => Judgment::Noul { yes: 0.9 },
            Primitive::Choice { .. } => Judgment::Choice {
                probabilities: vec![0.1, 0.8, 0.1],
            },
            Primitive::Score { .. } => Judgment::Score {
                probabilities: vec![0.1, 0.1, 0.8],
            },
            Primitive::Box { .. } => Judgment::Box {
                image_index: 0,
                bounds: [0.0, 0.0, 0.5, 1.0],
                confidence: 0.9,
            },
        }),
        Trial::Image(request) => Output::Images {
            // It accepts a size and returns its usual one.
            files: vec![painted(request)],
            quality: request.quality.clone(),
        },
    }
}

impl Subject for Able {
    fn ask<'a>(
        &'a self,
        trial: &'a Trial,
        _cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Output, Trouble>> {
        Box::pin(async move {
            self.asked.fetch_add(1, Ordering::Relaxed);
            if self.down.load(Ordering::Relaxed) {
                return Err(Trouble::Inconclusive);
            }
            Ok(able(trial))
        })
    }
}
