//! Every setting of the server, once: setting_list.in, with all that Admin › Settings shows of each.

use crate::settings::Value;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Text,
    Number,
    Flag,
    List,
}

impl Kind {
    /// As the settings page names it.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Text => "string",
            Kind::Number => "number",
            Kind::Flag => "boolean",
            Kind::List => "list",
        }
    }
}

/// What a setting is when nobody set it.
#[derive(Clone, Copy, Debug)]
pub enum Preset {
    Text(&'static str),
    Number(f64),
    Flag(bool),
    List(&'static [&'static str]),
}

impl Preset {
    pub fn value(self) -> Value {
        match self {
            Preset::Text(text) => Value::Text(text.into()),
            Preset::Number(n) => Value::Number(n),
            Preset::Flag(is_on) => Value::Bool(is_on),
            Preset::List(items) => {
                Value::List(items.iter().map(|item| (*item).to_string()).collect())
            }
        }
    }
}

pub struct Def {
    pub key: &'static str,
    /// The environment variable that sets it, too.
    pub env: Option<&'static str>,
    pub kind: Kind,
    pub preset: Preset,
    pub group: &'static str,
    pub label: &'static str,
    pub help: Option<&'static str>,
    /// Stored sealed, shown masked.
    pub secret: bool,
    /// Counts from the next start on, not at once.
    pub restart: bool,
    /// The environment's value beats a saved one.
    pub env_wins: bool,
    pub min: Option<f64>,
    pub max: Option<f64>,
    /// The only texts it may be.
    pub options: Option<&'static [&'static str]>,
}

pub static LIST: &[Def] = include!("setting_list.in");
