"""Offline trust-store check for the deployable credential requester image."""

import hashlib
from pathlib import Path
import re
import ssl
import sys
import unittest

import botocore.httpsession
import botocore.session
import certifi
import requests.certs


# Reviewed certifi 2026.10.19 bundle: 120 roots after removal of the
# compromised eMudhra emSign ECC Root CA - G3 from the previous 121-root bundle.
EXPECTED_CERTIFI_VERSION = "2026.10.19"
EXPECTED_BUNDLE_SHA256 = "50f79f98dac192b20dbf73f35c56f0b0c557ab267ff5199d1117cc1180b70785"
EMUDHRA_G3_SHA256 = "86a1ecba089c4a8d3bbe2734c612ba341d813e043cf9e8a862cd5c57a36bbe6b"
COMODO_AAA_SHA256 = "d7a7a0fb5d7e2731d771e9484ebcdef71d5f0c3e0a2948782bc83ee0ea699ef4"


def _pem_fingerprints(data: bytes) -> tuple[int, set[str]]:
    certs = re.findall(
        rb"-----BEGIN CERTIFICATE-----\s+.*?-----END CERTIFICATE-----",
        data,
        re.DOTALL,
    )
    fingerprints = {
        hashlib.sha256(ssl.PEM_cert_to_DER_cert(cert.decode("ascii"))).hexdigest()
        for cert in certs
    }
    return len(certs), fingerprints


class CredentialRequesterCATrustTests(unittest.TestCase):
    def test_installed_bundle_and_botocore_default_trust(self):
        # Require Python 3.13.18+, which enforces CPython's key-level SPKI
        # denylist against the compromised eMudhra intermediates (CVE-2026-115557).
        self.assertEqual(sys.version_info[:2], (3, 13))
        self.assertGreaterEqual(sys.version_info[:3], (3, 13, 18))

        bundle = Path(certifi.where())
        data = bundle.read_bytes()
        cert_count, fingerprints = _pem_fingerprints(data)

        self.assertEqual(certifi.__version__, EXPECTED_CERTIFI_VERSION)
        self.assertEqual(hashlib.sha256(data).hexdigest(), EXPECTED_BUNDLE_SHA256)
        self.assertEqual((cert_count, len(fingerprints)), (120, 120))
        self.assertNotIn(EMUDHRA_G3_SHA256, fingerprints)
        self.assertNotIn(COMODO_AAA_SHA256, fingerprints)
        self.assertEqual(requests.certs.where(), str(bundle))

        default_cafile = ssl.get_default_verify_paths().cafile
        self.assertIsNotNone(default_cafile)
        sys_count, sys_fingerprints = _pem_fingerprints(Path(default_cafile).read_bytes())
        self.assertGreaterEqual(sys_count, 100)
        self.assertNotIn(EMUDHRA_G3_SHA256, sys_fingerprints)
        self.assertNotIn(COMODO_AAA_SHA256, sys_fingerprints)

        session = botocore.session.get_session()
        self.assertIsNone(session.get_config_variable("ca_bundle"))
        client = session.create_client(
            "secretsmanager",
            region_name="us-east-2",
            aws_access_key_id="synthetic-access-key",
            aws_secret_access_key="synthetic-secret-key",
            aws_session_token="synthetic-session-token",
        )
        try:
            # Check the effective TLS verifier selected by this pinned Botocore
            # client, without sending a request or reading AWS credentials.
            verify = client._endpoint.http_session._verify
            self.assertEqual(botocore.httpsession.get_cert_path(verify), str(bundle))
        finally:
            client.close()


if __name__ == "__main__":
    unittest.main()
