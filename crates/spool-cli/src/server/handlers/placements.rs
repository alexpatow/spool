//! Placements: where a source's rows are now, for a source that follows
//! what Spool decided about them.

use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use spool::RowPlacementPage;
use spool::core::Seq;

use crate::server::App;
use crate::server::error::ApiResult;
use crate::server::request::{clamp_page_size, parse_query};
use crate::server::work::{ok_json, run_engine_work};

impl App {
    pub(in crate::server) async fn list_placements(
        &self,
        source: String,
        after: Seq,
        limit: u64,
    ) -> ApiResult<RowPlacementPage> {
        run_engine_work(self, move |engine| engine.placements(&source, after, limit)).await
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server) struct PlacementsQuery {
    after: Option<u64>,
    limit: Option<u64>,
}

/// `GET /v1/sources/{source}/placements?after=`: the source's rows whose
/// place changed after a log position. Ask again from the page's `through`
/// until it is the page's `head`.
pub(in crate::server) async fn list_placements(
    State(app): State<App>,
    Path(source): Path<String>,
    params: Result<Query<PlacementsQuery>, QueryRejection>,
) -> ApiResult {
    let params = parse_query(params)?;
    let after = Seq(params.after.unwrap_or(0));
    ok_json(
        app.list_placements(source, after, clamp_page_size(params.limit))
            .await?,
    )
}
