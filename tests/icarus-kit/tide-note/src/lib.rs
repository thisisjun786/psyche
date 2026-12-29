// SPDX-License-Identifier: AGPL-3.0-only
//! A product's own plugs. They know only psyche-outlets.
use psyche_outlets::{BoxFuture, outlets::*};

pub struct Tide(pub &'static str);

impl Plug<Heard> for Tide {
    fn name(&self) -> &str {
        "tide"
    }

    fn at<'a>(&'a self, _: &'a HeardIn, _: &'a Cx) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            Ok(vec![Note {
                text: format!("High tide at {}.", self.0),
                from: vec![],
                seen: Seen::ModelOnly,
            }])
        })
    }
}

pub struct Harbor;

impl Plug<ActBefore> for Harbor {
    fn name(&self) -> &str {
        "harbor-rules"
    }

    fn at<'a>(&'a self, act: &'a ActIn, _: &'a Cx) -> BoxFuture<'a, Result<Narrow, PlugError>> {
        Box::pin(async move {
            Ok(if act.outward {
                Narrow::Ask("Leaves the harbor.".into())
            } else {
                Narrow::NoObjection
            })
        })
    }
}
