import type { PcrEnvironment } from "../pcr";

/*
 * Maple's release-approval public keys, one per environment, shipped with the
 * SDK. These are the only keys that can approve a release; nothing fetched
 * from the network, carried in a bundle or listed in a snapshot can add or
 * replace one.
 *
 * Each key is compared with the signing pipeline’s reviewed copy in tests.
 * Local policy selects exactly one key; neither environment falls back.
 */

const DEV_APPROVAL_KEY_PEM = `-----BEGIN PUBLIC KEY-----
MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAE2IpJwjrA1Uuk4p8F3B48EFZ16K1vwRrj
s3YrvgrucBNiHrSxDFyg0aVSHeuWlRXamXRW9UWxol/c6m/cu1St8sjBm1nUvSK0
Bh96GUQzovL4yGvEYriCf3BY0m2+GtZv
-----END PUBLIC KEY-----
`;

const PROD_APPROVAL_KEY_PEM = `-----BEGIN PUBLIC KEY-----
MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAEVd4rmG1OqQa0bthwJsLgMTnJbU5JzDy9
lzStnHS6b2I/KNwOqfFxqxC/nkky76VDnERE4gIhVLfDK7hXklYdnlR3c4wrCXzL
GPfK9JprhAQmG7VUFSWsNt/dWW38bk7T
-----END PUBLIC KEY-----
`;

/** The locally selected environment’s approval key as SPKI PEM. */
export function approvalKeyPem(environment: PcrEnvironment): string {
  switch (environment) {
    case "development":
      return DEV_APPROVAL_KEY_PEM;
    case "production":
      return PROD_APPROVAL_KEY_PEM;
  }
}
