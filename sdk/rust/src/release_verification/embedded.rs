use crate::pcr::Pcr0Environment;

// The embedded release bundles ship under stable names; the PCR0 they attest
// is read from the .pcr0 file beside each bundle so a refresh rewrites data
// files only, never this module.
const DEVELOPMENT_PCR0: &str = include_str!("../../assets/release/development/development.pcr0");
const DEVELOPMENT_BUNDLE: &[u8] =
    include_bytes!("../../assets/release/development/development.sigstore.json");
const PRODUCTION_PCR0: &str = include_str!("../../assets/release/production/production.pcr0");
const PRODUCTION_BUNDLE: &[u8] =
    include_bytes!("../../assets/release/production/production.sigstore.json");

pub(super) fn embedded_bundle(
    environment: Pcr0Environment,
    pcr0_hex: &str,
) -> Option<&'static [u8]> {
    let (pcr0, bundle) = match environment {
        Pcr0Environment::Development => (DEVELOPMENT_PCR0.trim(), DEVELOPMENT_BUNDLE),
        Pcr0Environment::Production => (PRODUCTION_PCR0.trim(), PRODUCTION_BUNDLE),
    };
    let matches_measurement = pcr0_hex == pcr0;
    matches_measurement.then_some(bundle)
}

#[cfg(test)]
pub(crate) fn embedded_bundle_bytes(environment: Pcr0Environment) -> &'static [u8] {
    match environment {
        Pcr0Environment::Development => DEVELOPMENT_BUNDLE,
        Pcr0Environment::Production => PRODUCTION_BUNDLE,
    }
}
