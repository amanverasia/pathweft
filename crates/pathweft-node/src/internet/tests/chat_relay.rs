use super::*;
pub use crate::internet::lab::LabRelay as Mock;
pub fn settings(relays: &[Mock], limits: PublishLimits) -> Settings {
    Settings {
        generation: 1,
        network: "lab".into(),
        mode: ConnectorMode::Direct,
        selection: RelaySelectionPolicy {
            custom_only: true,
            custom: relays.iter().map(Mock::url).collect(),
            defaults: Default::default(),
        },
        relays: relays
            .iter()
            .map(|m| Relay {
                address: ApprovedRelay::lab(m.port),
                limits,
            })
            .collect(),
    }
}
