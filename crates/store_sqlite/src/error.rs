use tracing::warn;

#[derive(derive_more::Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    SqlxError(sqlx::Error),

    #[error(transparent)]
    StoreError(rustical_store::Error),

    // As in `rustical_store::Error`
    #[error("{}", rustical_ical::without_content(.0))]
    #[debug("IcalError({})", rustical_ical::without_content(_0))]
    IcalError(#[from] rustical_ical::Error),
}

impl Error {
    /// For something new that belongs to a principal: the database only knows that a foreign key
    /// is wrong if the principal does not exist
    pub(crate) fn missing_principal(err: sqlx::Error) -> Self {
        match err {
            sqlx::Error::Database(err) if err.is_foreign_key_violation() => {
                Self::StoreError(rustical_store::Error::NotFound)
            }
            err => err.into(),
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(value: sqlx::Error) -> Self {
        match value {
            sqlx::Error::RowNotFound => Self::StoreError(rustical_store::Error::NotFound),
            sqlx::Error::Database(err) => {
                if err.is_unique_violation() {
                    warn!("{err}");
                    Self::StoreError(rustical_store::Error::AlreadyExists)
                } else {
                    Self::SqlxError(sqlx::Error::Database(err))
                }
            }
            err => Self::SqlxError(err),
        }
    }
}

impl From<Error> for rustical_store::Error {
    fn from(value: Error) -> Self {
        match value {
            Error::SqlxError(err) => Self::Other(err.into()),
            Error::IcalError(err) => Self::IcalError(err),
            Error::StoreError(err) => err,
        }
    }
}

impl From<rustical_store::Error> for Error {
    fn from(value: rustical_store::Error) -> Self {
        Self::StoreError(value)
    }
}
