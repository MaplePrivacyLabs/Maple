//! Helpers shared by the test modules. They read the embedded release
//! bundles, which change on every release refresh, so measurements and PCR
//! tuples are derived from the bundles themselves and never pinned here.

use super::bundle::MeasurementTuple;
use super::embedded;
use crate::pcr::Pcr0Environment;

pub(in crate::release_verification) fn embedded_bundle_measurements(
    environment: Pcr0Environment,
) -> MeasurementTuple {
    let bytes = embedded::embedded_bundle_bytes(environment);
    let bundle: serde_json::Value =
        serde_json::from_slice(bytes).expect("an embedded bundle is JSON");
    let payload = bundle["dsseEnvelope"]["payload"]
        .as_str()
        .expect("an embedded bundle carries a payload");
    use base64::Engine as _;
    let payload = base64::engine::general_purpose::STANDARD
        .decode(payload)
        .expect("the embedded payload is base64");
    let statement: serde_json::Value =
        serde_json::from_slice(&payload).expect("the embedded payload is JSON");
    let measurements = &statement["predicate"]["measurements"];
    let pcr = |name: &str| {
        hex::decode(
            measurements[name]
                .as_str()
                .expect("the embedded statement names its measurements"),
        )
        .expect("the embedded measurements are hex")
        .try_into()
        .expect("each measurement is a SHA-384 digest")
    };
    MeasurementTuple {
        pcr0: pcr("PCR0"),
        pcr1: pcr("PCR1"),
        pcr2: pcr("PCR2"),
    }
}

pub(crate) fn embedded_release_pcr_bytes(environment: Pcr0Environment) -> [[u8; 48]; 3] {
    let measurements = embedded_bundle_measurements(environment);
    [measurements.pcr0, measurements.pcr1, measurements.pcr2]
}
