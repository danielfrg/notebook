use laravel::inertia::{self, Props, props};
use laravel::prelude::*;

pub struct HandleInertiaRequests;

impl inertia::Middleware for HandleInertiaRequests {
    /// The page holds nothing of its own: it reads everything through the API.
    async fn share(&self, _request: &Request) -> laravel::Result<Props> {
        Ok(props! {})
    }
}
