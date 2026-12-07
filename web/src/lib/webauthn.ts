// Passkeys in the browser: pxd sends WebAuthn options with binary fields as base64url (the JSON
// form); the browser API wants ArrayBuffers, and its answers go back as base64url.

const toBuf = (s: string) => {
  const b = atob(s.replace(/-/g, '+').replace(/_/g, '/') + '='.repeat((4 - (s.length % 4)) % 4));
  return Uint8Array.from(b, (c) => c.charCodeAt(0)).buffer;
};
const toB64 = (b: ArrayBuffer) =>
  btoa(String.fromCharCode(...new Uint8Array(b))).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');

type Cred = { type: 'public-key'; id: string };
const creds = (l?: Cred[]) => l?.map((c) => ({ type: c.type, id: toBuf(c.id) }));

/** Whether this browser, on this page, can use passkeys at all. */
export const passkeysHere = () =>
  typeof window !== 'undefined' && !!window.PublicKeyCredential && window.isSecureContext && !/^[\d.]+$|^\[/.test(location.hostname);

/** What went wrong, in words, for a WebAuthn error (a cancel is common: say so plainly). */
export function webauthnError(e: unknown): string {
  if (e instanceof DOMException) {
    if (e.name === 'NotAllowedError') return 'Cancelled, or the passkey took too long.';
    if (e.name === 'InvalidStateError') return 'That passkey is added already.';
    if (e.name === 'SecurityError') return 'The browser refused: passkeys need the PDU opened by its name over HTTPS, with a certificate it trusts.';
  }
  return e instanceof Error ? e.message : 'The passkey failed.';
}

// eslint-disable-next-line @typescript-eslint/no-explicit-any
export async function createPasskey(o: any) {
  const c = (await navigator.credentials.create({
    publicKey: {
      ...o,
      challenge: toBuf(o.challenge),
      user: { ...o.user, id: toBuf(o.user.id) },
      excludeCredentials: creds(o.excludeCredentials),
    },
  })) as PublicKeyCredential | null;
  if (!c) throw new Error('No passkey was made.');
  const r = c.response as AuthenticatorAttestationResponse;
  return { clientDataJSON: toB64(r.clientDataJSON), attestationObject: toB64(r.attestationObject) };
}

// eslint-disable-next-line @typescript-eslint/no-explicit-any
export async function usePasskey(o: any) {
  const c = (await navigator.credentials.get({
    publicKey: { ...o, challenge: toBuf(o.challenge), allowCredentials: creds(o.allowCredentials) },
  })) as PublicKeyCredential | null;
  if (!c) throw new Error('No passkey was used.');
  const r = c.response as AuthenticatorAssertionResponse;
  return {
    id: toB64(c.rawId),
    clientDataJSON: toB64(r.clientDataJSON),
    authenticatorData: toB64(r.authenticatorData),
    signature: toB64(r.signature),
  };
}
