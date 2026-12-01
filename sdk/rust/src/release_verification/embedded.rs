use crate::pcr::Pcr0Environment;

const DEVELOPMENT_PCR0: &str = "9caf0196d84084520477ddb71097be01fedcf2fa9aa18c3864891a6c3b833f549e74720697314986cbe439bffdd3c6ce";
const DEVELOPMENT_BUNDLE: &[u8] = include_bytes!("../../assets/release/development/9caf0196d84084520477ddb71097be01fedcf2fa9aa18c3864891a6c3b833f549e74720697314986cbe439bffdd3c6ce.json");
const PRODUCTION_PCR0: &str = "1441e85edceb363a853f1ced82ba9d4576ff4fa35651efd22619da6657769dab71cdacc3062a6327f948e7d39cb8da05";
const PRODUCTION_BUNDLE: &[u8] = include_bytes!("../../assets/release/production/1441e85edceb363a853f1ced82ba9d4576ff4fa35651efd22619da6657769dab71cdacc3062a6327f948e7d39cb8da05.json");

pub(super) fn embedded_bundle(
    environment: Pcr0Environment,
    pcr0_hex: &str,
) -> Option<&'static [u8]> {
    let (pcr0, bundle) = match environment {
        Pcr0Environment::Development => (DEVELOPMENT_PCR0, DEVELOPMENT_BUNDLE),
        Pcr0Environment::Production => (PRODUCTION_PCR0, PRODUCTION_BUNDLE),
    };
    let matches_measurement = pcr0_hex == pcr0;
    matches_measurement.then_some(bundle)
}
