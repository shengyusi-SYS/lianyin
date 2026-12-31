//! One draft per open editor. A row number is local to this immutable list
//! of complete device IDs. Only the changed IDs cross the command boundary.
use lianyin_share::structs::{
    audio_format::{ChannelSource, OutputChannelMap},
    player_state::{ZoneChannelChanges, ZoneOutputChannels},
};
use std::num::NonZeroU16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    Auto,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Jack {
    Source(ChannelSource),
    Input(usize, NonZeroU16),
}

pub struct Output {
    pub id: String,
    pub width: u16,
    pub map: Option<OutputChannelMap>,
    original: Option<OutputChannelMap>,
}

impl Output {
    pub fn ports(&self) -> impl Iterator<Item = NonZeroU16> + '_ {
        (1..=self.width).filter_map(NonZeroU16::new).chain(
            self.original
                .iter()
                .flat_map(|wiring| wiring.keys().copied())
                .filter(|port| port.get() > self.width),
        )
    }

    /// An empty explicit map mutes every port. None keeps automatic routing.
    pub fn silent(&self) -> bool {
        silent(self.map.as_ref())
    }

    pub fn changed(&self) -> bool {
        self.original != self.map
    }
}

pub fn silent(map: Option<&OutputChannelMap>) -> bool {
    map.is_some_and(|map| map.is_empty())
}

pub fn role(map: Option<&OutputChannelMap>, width: u16) -> Option<Role> {
    let Some(map) = map else { return Some(Role::Auto) };
    let (last, sources) = map.last_key_value()?;
    if (width != 0 && last.get() != width)
        || usize::from(last.get()) != map.len()
        || sources.len() != 1
        || map.values().any(|s| s != sources)
    {
        return None;
    }
    match sources.first()? {
        ChannelSource::L => Some(Role::Left),
        ChannelSource::R => Some(Role::Right),
        _ => None,
    }
}

pub struct Draft {
    pub outputs: Vec<Output>,
    pub picked: Option<Jack>,
}

impl Draft {
    pub fn new<'a>(outputs: impl IntoIterator<Item = (&'a str, u16)>, saved: &ZoneOutputChannels) -> Self {
        let outputs = outputs
            .into_iter()
            .map(|(id, width)| {
                let original = saved.get(id).cloned();
                Output {
                    id: id.to_owned(),
                    width,
                    map: original.clone(),
                    original,
                }
            })
            .collect();
        Self { outputs, picked: None }
    }

    pub fn role(&self, row: usize) -> Option<Role> {
        let output = &self.outputs[row];
        role(output.map.as_ref(), output.width)
    }

    pub fn assign(&mut self, row: usize, role: Role) {
        let output = &mut self.outputs[row];
        self.picked = None;
        let source = match role {
            Role::Auto => {
                output.map = None;
                return;
            }
            Role::Left => ChannelSource::L,
            Role::Right => ChannelSource::R,
        };
        if output.width != 0 {
            let map = output.map.get_or_insert_default();
            for port in (1..=output.width).filter_map(NonZeroU16::new) {
                map.insert(port, [source].into());
            }
        }
    }

    pub fn connected(&self, row: usize, port: NonZeroU16, source: ChannelSource) -> bool {
        self.outputs[row]
            .map
            .as_ref()
            .and_then(|map| map.get(&port))
            .is_some_and(|set| set.contains(&source))
    }

    /// Selecting either side pins it until the same jack is selected again.
    pub fn pick(&mut self, jack: Jack) {
        use Jack::*;
        let (row, port, source) = match (self.picked, jack) {
            (Some(Source(source)), Input(row, port)) | (Some(Input(row, port)), Source(source)) => (row, port, source),
            _ => {
                self.picked = (self.picked != Some(jack)).then_some(jack);
                return;
            }
        };
        let output = &mut self.outputs[row];
        if let Some(map) = &mut output.map
            && let Some(group) = map.get_mut(&port)
            && group.remove(&source)
        {
            if group.is_empty() {
                map.remove(&port);
                if port.get() > output.width && self.picked == Some(Input(row, port)) {
                    self.picked = None;
                }
            }
        } else if port.get() <= output.width {
            output
                .map
                .get_or_insert_default()
                .entry(port)
                .or_default()
                .insert(source);
        }
    }

    pub fn changes(&self) -> ZoneChannelChanges {
        self.outputs
            .iter()
            .filter(|row| row.changed())
            .map(|row| (row.id.clone(), row.map.clone()))
            .collect()
    }
}
