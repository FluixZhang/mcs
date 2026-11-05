use std::net::{IpAddr, SocketAddr};

const DEFAULT_HOST: IpAddr = IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED);
const DEFAULT_PORT: u16 = 8080;

#[derive(Debug, PartialEq, Eq)]
pub struct ListenConfig {
    host: IpAddr,
    port: u16,
}

impl ListenConfig {
    pub fn from_env() -> Result<Self, String> {
        Self::from_vars(|name| std::env::var(name))
    }

    fn from_vars(
        mut get: impl FnMut(&str) -> Result<String, std::env::VarError>,
    ) -> Result<Self, String> {
        let mut read = |name| match get(name) {
            Ok(value) => Ok(Some(value)),
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(error) => Err(format!("Invalid {name}: {error}")),
        };
        let host = read("HOST")?;
        let port = read("PORT")?;
        Ok(Self {
            host: match host {
                Some(value) => value.parse().map_err(|_| {
                    format!("Invalid HOST {value:?}: expected an IPv4 or IPv6 address")
                })?,
                None => DEFAULT_HOST,
            },
            port: match port {
                Some(value) => value.parse().map_err(|_| {
                    format!("Invalid PORT {value:?}: expected an integer from 0 to 65535")
                })?,
                None => DEFAULT_PORT,
            },
        })
    }

    pub fn addr(&self) -> SocketAddr {
        SocketAddr::new(self.host, self.port)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(host: Option<&str>, port: Option<&str>) -> Result<SocketAddr, String> {
        ListenConfig::from_vars(|name| {
            match name {
                "HOST" => host,
                "PORT" => port,
                _ => unreachable!(),
            }
            .map(str::to_owned)
            .ok_or(std::env::VarError::NotPresent)
        })
        .map(|config| config.addr())
    }

    #[test]
    fn defaults_and_independent_overrides() {
        assert_eq!(parse(None, None).unwrap(), "0.0.0.0:8080".parse().unwrap());
        assert_eq!(
            parse(None, Some("9000")).unwrap(),
            "0.0.0.0:9000".parse().unwrap()
        );
        assert_eq!(
            parse(Some("127.0.0.1"), None).unwrap(),
            "127.0.0.1:8080".parse().unwrap()
        );
        assert_eq!(
            parse(Some("::1"), Some("1234")).unwrap(),
            "[::1]:1234".parse().unwrap()
        );
        assert_eq!(parse(None, Some("0")).unwrap().port(), 0);
        assert_eq!(parse(None, Some("65535")).unwrap().port(), 65535);
    }

    #[test]
    fn invalid_values_never_fall_back() {
        for host in [
            "",
            " ",
            "localhost",
            "127.0.0.999",
            "127.0.0.1:8080",
            "[::1]",
        ] {
            assert!(parse(Some(host), None).unwrap_err().contains("HOST"));
        }
        for port in ["", " ", "abc", "-1", "65536", "8080 ", "1.5"] {
            assert!(parse(None, Some(port)).unwrap_err().contains("PORT"));
        }
    }

    #[test]
    fn non_unicode_environment_is_an_error() {
        let error = ListenConfig::from_vars(|name| {
            if name == "PORT" {
                Err(std::env::VarError::NotUnicode("invalid".into()))
            } else {
                Err(std::env::VarError::NotPresent)
            }
        })
        .unwrap_err();
        assert!(error.contains("PORT"));
    }
}
