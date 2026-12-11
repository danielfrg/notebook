use laravel::prelude::*;
use serde::Serialize;

use crate::go::Json;
use crate::http::{Detail, blocking, json, problem_with, query, refusal, vault_not_found};
use crate::notebook::Notebook;
use crate::vault::time::Moment;
use crate::vault::{SearchOptions, Snippet};

/// The most that a search returns, and what it returns when it is not asked for fewer.
const MAX_HITS: i64 = 50;

/// A note that a search found.
#[derive(Serialize)]
struct Hit {
    path: String,
    /// The name of the file without `.md`.
    title: String,
    /// Higher ranks first: a term in the name counts more than one in the path, and that more
    /// than one in the text.
    score: usize,
    modified: Moment,
    /// The first lines that hold a term, as they are written; none for a note that was found
    /// by its path alone.
    snippets: Vec<Snippet>,
}

#[derive(Serialize)]
struct Hits {
    /// Best first.
    hits: Vec<Hit>,
}

/// Searches the notes of a vault for `q`: words, or a "phrase" in quotes. Every one has to
/// match, in the path or in the text, and case and accents do not matter. `limit` asks for
/// fewer than 50 hits: a value above 50, or not above 0, is 50.
pub async fn index(notebook: Inject<Notebook>, Params(vault): Params<String>, request: Request) -> Response {
    let query_string = request.uri().query();
    let limit = String::from_utf8_lossy(&query::bytes(query_string, "limit")).into_owned();
    let limit = match limit.as_str() {
        "" => MAX_HITS,
        text => match text.parse::<i64>() {
            Ok(limit) if (1..=MAX_HITS).contains(&limit) => limit,
            Ok(_) => MAX_HITS,
            Err(_) => {
                return problem_with(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "validation failed",
                    &[Detail {
                        message: "invalid integer".to_owned(),
                        location: "query.limit".to_owned(),
                        value: Some(Json::from(text)),
                    }],
                );
            }
        },
    };
    let Some(vault) = notebook.vault(&vault) else {
        return vault_not_found();
    };
    let words = crate::go::lossy(&query::bytes(query_string, "q"));
    let options = SearchOptions {
        limit: usize::try_from(limit).ok(),
        visible: None,
    };
    let found = blocking(move || vault.search(&words, &options)).await;

    match found {
        Ok(hits) => json(
            StatusCode::OK,
            &Hits {
                hits: hits
                    .into_iter()
                    .map(|hit| Hit {
                        path: hit.path,
                        title: hit.title,
                        score: hit.score,
                        modified: hit.modified,
                        snippets: hit.snippets,
                    })
                    .collect(),
            },
        ),
        Err(error) => refusal(&error),
    }
}
