use std::{future::Future, pin::Pin, sync::Arc};

use axum::body::Bytes;
use serde::de::DeserializeOwned;

use super::response::{IntoInvocationResponse, Response};
use crate::RequestContext;

pub(crate) type BoxError = Box<dyn std::error::Error + Send + Sync>;
type HandlerFuture = Pin<Box<dyn Future<Output = Result<Response, HandlerError>> + Send>>;

pub(crate) enum HandlerError {
    Decode(serde_json::Error),
    Failed(BoxError),
}

/**
 The items in this module are public so that the public handler trait can refer
 to them. The module is private, so other crates cannot name them.
**/
mod sealed {
    use super::*;

    #[derive(Clone)]
    pub struct Erased(pub(super) Arc<dyn Fn(Bytes, RequestContext) -> HandlerFuture + Send + Sync>);

    impl Erased {
        pub(crate) fn call(&self, body: Bytes, ctx: RequestContext) -> HandlerFuture {
            (self.0)(body, ctx)
        }
    }

    impl std::fmt::Debug for Erased {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Erased")
        }
    }

    pub trait Sealed<Marker> {
        fn erase(self) -> Erased;
    }
}
pub(crate) use sealed::{Erased, Sealed};

/// An async function that handles `POST /invocations`.
///
/// It is implemented for functions and closures with these signatures:
///
/// - `async fn(Req) -> Result<O, E>`
/// - `async fn(Req, RequestContext) -> Result<O, E>`
///
/// `Req` is any [`DeserializeOwned`] type, for example `serde_json::Value` for an
/// untyped payload. `O` is any [`IntoInvocationResponse`] type. `E` converts into a
/// boxed error and its `Display` text becomes the `500` error body.
///
/// The `Marker` parameter only separates the two signatures. The compiler infers it.
///
/// This trait is sealed. Other crates cannot implement it.
pub trait InvocationHandler<Marker>: Sealed<Marker> {}

impl<T: Sealed<Marker>, Marker> InvocationHandler<Marker> for T {}

fn erase<Req, Fut, O, E>(call: impl Fn(Req, RequestContext) -> Fut + Send + Sync + 'static) -> Erased
where
    Req: DeserializeOwned + Send + 'static,
    Fut: Future<Output = Result<O, E>> + Send + 'static,
    O: IntoInvocationResponse,
    E: Into<BoxError>,
{
    let call = Arc::new(call);
    Erased(Arc::new(move |body, ctx| {
        let call = call.clone();
        Box::pin(async move {
            let request = serde_json::from_slice(&body).map_err(HandlerError::Decode)?;
            drop(body);
            match call(request, ctx).await {
                Ok(output) => Ok(output.into_invocation_response()),
                Err(error) => Err(HandlerError::Failed(error.into())),
            }
        })
    }))
}

impl<F, Fut, Req, O, E> Sealed<(Req,)> for F
where
    F: Fn(Req) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<O, E>> + Send + 'static,
    Req: DeserializeOwned + Send + 'static,
    O: IntoInvocationResponse,
    E: Into<BoxError>,
{
    fn erase(self) -> Erased {
        erase(move |request, _ctx| self(request))
    }
}

impl<F, Fut, Req, O, E> Sealed<(Req, RequestContext)> for F
where
    F: Fn(Req, RequestContext) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<O, E>> + Send + 'static,
    Req: DeserializeOwned + Send + 'static,
    O: IntoInvocationResponse,
    E: Into<BoxError>,
{
    fn erase(self) -> Erased {
        erase(self)
    }
}
