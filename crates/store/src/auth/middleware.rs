use super::AuthenticationProvider;
use axum::{extract::Request, response::Response};
use futures_core::future::BoxFuture;
use headers::{Authorization, HeaderMapExt, authorization::Basic};
use rustical_dav::resource::PrincipalAliases;
use std::{
    sync::Arc,
    task::{Context, Poll},
};
use tower::{Layer, Service};
use tower_sessions::Session;
use tracing::{Instrument, info_span};

/// The id of the principal that is called `name`. If that is an earlier one of its ids, the answer
/// has to use it too.
async fn resolve<AP: AuthenticationProvider>(
    auth_provider: &AP,
    name: String,
    aliases: &mut PrincipalAliases,
) -> String {
    if let Ok(Some(id)) = auth_provider.get_principal_of_alias(&name).await {
        aliases.add(id.clone(), name);
        return id;
    }
    name
}

pub struct AuthenticationLayer<AP: AuthenticationProvider> {
    auth_provider: Arc<AP>,
    for_devices: bool,
}

impl<AP: AuthenticationProvider> Clone for AuthenticationLayer<AP> {
    fn clone(&self) -> Self {
        Self {
            auth_provider: self.auth_provider.clone(),
            for_devices: self.for_devices,
        }
    }
}

impl<AP: AuthenticationProvider> AuthenticationLayer<AP> {
    pub const fn new(auth_provider: Arc<AP>) -> Self {
        Self {
            auth_provider,
            for_devices: false,
        }
    }

    /// Devices can also use an id that the principal had before it was moved
    #[must_use]
    pub const fn for_devices(mut self) -> Self {
        self.for_devices = true;
        self
    }
}

impl<S, AP: AuthenticationProvider> Layer<S> for AuthenticationLayer<AP> {
    type Service = AuthenticationMiddleware<S, AP>;

    fn layer(&self, inner: S) -> Self::Service {
        Self::Service {
            inner,
            auth_provider: self.auth_provider.clone(),
            for_devices: self.for_devices,
        }
    }
}

pub struct AuthenticationMiddleware<S, AP: AuthenticationProvider> {
    inner: S,
    auth_provider: Arc<AP>,
    for_devices: bool,
}

impl<S: Clone, AP: AuthenticationProvider> Clone for AuthenticationMiddleware<S, AP> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            auth_provider: self.auth_provider.clone(),
            for_devices: self.for_devices,
        }
    }
}

impl<S, AP: AuthenticationProvider> Service<Request> for AuthenticationMiddleware<S, AP>
where
    S: Service<Request, Response = Response> + Send + Clone + 'static,
    S::Future: Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = BoxFuture<'static, Result<Self::Response, Self::Error>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut request: Request) -> Self::Future {
        let auth_header: Option<Authorization<Basic>> = request.headers().typed_get();
        let ap = self.auth_provider.clone();
        let for_devices = self.for_devices;
        let mut inner = self.inner.clone();

        Box::pin(async move {
            if let Some(session) = request.extensions().get::<Session>()
                && let Ok(Some(user_id)) = session.get::<String>("user").await
                && let Ok(Some(user)) = ap.get_enabled_principal(&user_id).await
            {
                request.extensions_mut().insert(user);
            }

            if let Some(auth) = auth_header {
                // This is a bodge to allow users to act on behalf of a principal they control.
                // For example if alice is member of group.people she could authenticate as
                // alice$group.people
                // This is a workaround to support group calendars on Apple devices and will
                // probably be removed once proper sharing is finally implemented.
                let user_id = auth.username();
                let (user_id, impersonating) = if let Some((a, b)) = user_id.split_once('$') {
                    (a, Some(b))
                } else {
                    (user_id, None)
                };
                let password = auth.password();
                // A device that was set up before the principal was moved to its present id. The
                // token decides, so somebody else who has the name now gets nowhere with it.
                let mut aliases = request
                    .extensions()
                    .get::<PrincipalAliases>()
                    .cloned()
                    .unwrap_or_default();
                let mut user_id = user_id.to_owned();
                let mut impersonating = impersonating.map(ToOwned::to_owned);
                if for_devices {
                    user_id = resolve(ap.as_ref(), user_id, &mut aliases).await;
                    if let Some(id) = impersonating {
                        impersonating = Some(resolve(ap.as_ref(), id, &mut aliases).await);
                    }
                }

                if let Ok(Some(user)) = ap
                    .validate_app_token(&user_id, password)
                    .instrument(info_span!("validate_user_token"))
                    .await
                {
                    request.extensions_mut().insert(aliases);
                    // Make sure user is authorized to impersonate another principal
                    if let Some(impersonating) = impersonating {
                        if user.memberships().contains(&impersonating.as_str())
                            && let Ok(Some(impersonating)) =
                                ap.get_enabled_principal(&impersonating).await
                        {
                            request.extensions_mut().insert(impersonating);
                        }
                    } else {
                        request.extensions_mut().insert(user);
                    }
                }
            }

            let response = inner.call(request).await?;
            Ok(response)
        })
    }
}
