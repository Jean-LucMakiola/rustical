use http::Uri;

pub trait PrincipalUri: 'static + Clone + Send + Sync {
    fn principal_collection(&self) -> Uri;
    fn principal_uri(&self, principal: &str) -> Uri;
}

/// The names a request uses for principals instead of their ids, because they had them before.
///
/// Its answer has to use the same ones: a client that finds its collections at another address
/// treats them as new, and those it knows as deleted.
#[derive(Debug, Clone, Default)]
pub struct PrincipalAliases(Vec<(String, String)>);

impl PrincipalAliases {
    /// If there are several names for the principal `id`, the first one counts
    pub fn add(&mut self, id: String, name: String) {
        self.0.push((id, name));
    }

    #[must_use]
    pub fn name_of<'a>(&'a self, id: &'a str) -> &'a str {
        self.0
            .iter()
            .find(|(principal, _)| principal == id)
            .map_or(id, |(_, name)| name)
    }
}
