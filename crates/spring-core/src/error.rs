use std::fmt;

/// Every failure produced by the framework funnels through this type so bean
/// creation errors, configuration errors and AOP errors can carry context.
#[derive(Debug)]
pub enum SpringError {
    MissingConfig {
        key: String,
    },
    Config {
        key: String,
        message: String,
    },
    MissingBean {
        name: String,
    },
    NoBeanOfType {
        type_name: String,
    },
    AmbiguousBean {
        type_name: String,
        candidates: Vec<String>,
    },
    CircularDependency {
        path: String,
    },
    BeanCreation {
        name: String,
        message: String,
    },
    BeanState {
        name: String,
        message: String,
    },
    TypeMismatch {
        name: String,
        expected: String,
    },
    InvalidDefinition {
        message: String,
    },
    Aop {
        message: String,
    },
    Io {
        message: String,
    },
    ConfigParse {
        message: String,
    },
    Dashboard {
        message: String,
    },
    Lifecycle {
        name: String,
        phase: String,
        message: String,
    },
    Runner {
        name: String,
        message: String,
    },
    ConditionNotMet {
        name: String,
        condition: String,
    },
    Server {
        name: String,
        message: String,
    },
    Shutdown,
    Other {
        message: String,
    },
}

pub type SpringResult<T> = Result<T, SpringError>;

impl SpringError {
    pub fn config(key: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Config {
            key: key.into(),
            message: message.into(),
        }
    }

    pub fn bean_creation(name: impl Into<String>, message: impl Into<String>) -> Self {
        Self::BeanCreation {
            name: name.into(),
            message: message.into(),
        }
    }

    pub fn invalid_definition(message: impl Into<String>) -> Self {
        Self::InvalidDefinition {
            message: message.into(),
        }
    }

    pub fn aop(message: impl Into<String>) -> Self {
        Self::Aop {
            message: message.into(),
        }
    }

    pub fn lifecycle(
        name: impl Into<String>,
        phase: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self::Lifecycle {
            name: name.into(),
            phase: phase.into(),
            message: message.into(),
        }
    }

    pub fn condition_not_met(name: impl Into<String>, condition: impl Into<String>) -> Self {
        Self::ConditionNotMet {
            name: name.into(),
            condition: condition.into(),
        }
    }

    pub fn runner(name: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Runner {
            name: name.into(),
            message: message.into(),
        }
    }

    pub fn server(name: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Server {
            name: name.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for SpringError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingConfig { key } => {
                write!(f, "missing configuration property `{key}`")
            }
            Self::Config { key, message } => {
                write!(f, "invalid configuration property `{key}`: {message}")
            }
            Self::MissingBean { name } => write!(f, "no bean named `{name}` is defined"),
            Self::NoBeanOfType { type_name } => {
                write!(f, "no bean of type `{type_name}` is defined")
            }
            Self::AmbiguousBean {
                type_name,
                candidates,
            } => write!(
                f,
                "multiple beans of type `{type_name}` are defined ({}); mark one as primary or qualify the injection",
                candidates.join(", ")
            ),
            Self::CircularDependency { path } => {
                write!(f, "circular bean dependency detected: {path}")
            }
            Self::BeanCreation { name, message } => {
                write!(f, "failed to create bean `{name}`: {message}")
            }
            Self::BeanState { name, message } => {
                write!(f, "bean `{name}` is in an invalid state: {message}")
            }
            Self::TypeMismatch { name, expected } => write!(
                f,
                "bean `{name}` could not be cast to the expected type `{expected}`"
            ),
            Self::InvalidDefinition { message } => {
                write!(f, "invalid bean definition: {message}")
            }
            Self::Aop { message } => write!(f, "AOP failure: {message}"),
            Self::Io { message } => write!(f, "I/O error: {message}"),
            Self::ConfigParse { message } => {
                write!(f, "could not parse configuration: {message}")
            }
            Self::Dashboard { message } => write!(f, "dashboard error: {message}"),
            Self::Lifecycle {
                name,
                phase,
                message,
            } => write!(f, "bean `{name}` failed during {phase}: {message}"),
            Self::Runner { name, message } => {
                write!(f, "runner `{name}` failed: {message}")
            }
            Self::Server { name, message } => {
                write!(f, "server `{name}` failed: {message}")
            }
            Self::ConditionNotMet { name, condition } => write!(
                f,
                "bean `{name}` is disabled because its condition is not satisfied ({condition})"
            ),
            Self::Shutdown => write!(f, "application context is shutting down"),
            Self::Other { message } => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for SpringError {}

impl From<std::io::Error> for SpringError {
    fn from(value: std::io::Error) -> Self {
        Self::Io {
            message: value.to_string(),
        }
    }
}

impl From<toml::de::Error> for SpringError {
    fn from(value: toml::de::Error) -> Self {
        Self::ConfigParse {
            message: value.to_string(),
        }
    }
}

impl From<serde_json::Error> for SpringError {
    fn from(value: serde_json::Error) -> Self {
        Self::ConfigParse {
            message: value.to_string(),
        }
    }
}
