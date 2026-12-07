# Test certificates and keys

Throwaway pairs made with `openssl` for the certificate-install tests (`src/tls.rs`, `tests/api.rs`).
They protect nothing and are never installed on a PDU.

| Files | What |
|---|---|
| `p384-cert.pem`, `p384-key.pem` | ECDSA P-384, PKCS#8; for `pdu.example` and 192.0.2.10 |
| `rsa-cert.pem`, `rsa-key.pem`, `rsa-pkcs1-key.pem` | RSA 2048 (`rsa.example`), the key as PKCS#8 and PKCS#1 |
| `sec1-cert.pem`, `sec1-key.pem` | ECDSA P-256, the key as SEC1 (`EC PRIVATE KEY`) |
| `expired-cert.pem`, `expired-key.pem` | valid 2020-2021 only |
