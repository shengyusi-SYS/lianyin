#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ListenPortValidationError {
    NotNumber,
    OutOfRange,
}

pub(crate) fn parse_listen_port_input(input: &str) -> Result<Option<u16>, ListenPortValidationError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let port = trimmed
        .parse::<u32>()
        .map_err(|_| ListenPortValidationError::NotNumber)?;
    if !(1..=u16::MAX as u32).contains(&port) {
        return Err(ListenPortValidationError::OutOfRange);
    }
    Ok(Some(port as u16))
}

#[cfg(test)]
mod tests {
    use super::{ListenPortValidationError, parse_listen_port_input};

    #[test]
    fn parse_listen_port_input_accepts_trimmed_valid_port() {
        assert_eq!(parse_listen_port_input("  "), Ok(None));
        assert_eq!(parse_listen_port_input(" 12121 "), Ok(Some(12121)));
    }

    #[test]
    fn parse_listen_port_input_rejects_invalid_format() {
        assert_eq!(
            parse_listen_port_input("abc"),
            Err(ListenPortValidationError::NotNumber)
        );
        assert_eq!(parse_listen_port_input("0"), Err(ListenPortValidationError::OutOfRange));
        assert_eq!(
            parse_listen_port_input("65536"),
            Err(ListenPortValidationError::OutOfRange)
        );
    }
}
