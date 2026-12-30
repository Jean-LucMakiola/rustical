use caldata::{parser::ParserError, types::CalDateTimeError};

/// What is wrong with an object, for the log. The error itself can quote the object, such as a
/// title in the place of a date.
#[must_use]
pub fn without_content(err: &ParserError) -> String {
    let problem = match err {
        // These only have numbers of lines and names of properties from the standards
        ParserError::EmptyInput
        | ParserError::TooManyComponents
        | ParserError::NotComplete
        | ParserError::MissingHeader
        | ParserError::ContentLineError(_)
        | ParserError::MissingProperty(_)
        | ParserError::MissingUID
        | ParserError::PropertyConflict(_)
        | ParserError::InvalidCalscale
        | ParserError::InvalidVersion
        | ParserError::MultipleMainObjects
        | ParserError::DifferingUIDs
        | ParserError::MissingRecurId
        | ParserError::DtstartNotMatchingRecurId => return err.to_string(),
        ParserError::InvalidComponent(_) => "invalid component",
        ParserError::InvalidDuration(_)
        | ParserError::DateTime(CalDateTimeError::InvalidDurationFormat(_)) => "invalid duration",
        ParserError::InvalidPropertyValue(_) => "invalid property value",
        ParserError::InvalidPropertyType(_) => "invalid property value type",
        ParserError::RRule(_) => "invalid recurrence rule",
        ParserError::DateTime(
            CalDateTimeError::InvalidOlson(_) | CalDateTimeError::InvalidTZID(_),
        ) => "invalid timezone",
        ParserError::DateTime(CalDateTimeError::LocalTimeGap) => {
            "time does not exist because of a gap in local time"
        }
        ParserError::DateTime(CalDateTimeError::InvalidPeriodFormat(_)) => "invalid period",
        ParserError::DateTime(_) => "invalid date or time",
    };
    problem.to_owned()
}
