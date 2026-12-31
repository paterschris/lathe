export function base64ToBytes(value: string): Uint8Array {
  const normalized = value.replace(/-/g, "+").replace(/_/g, "/");
  const padded = normalized + "=".repeat((4 - (normalized.length % 4)) % 4);
  return Uint8Array.from(atob(padded), (char) => char.charCodeAt(0));
}

export function bytesToBase64(bytes: Uint8Array, url = false): string {
  const encoded = btoa(String.fromCharCode(...bytes));
  return url ? encoded.replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "") : encoded;
}

// Ids are derived from the signing key, so a desktop needs no registration:
// whoever proves possession of the key behind an id owns it.
export async function idForPublicKey(publicKey: Uint8Array): Promise<string> {
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", publicKey));
  return bytesToBase64(digest.slice(0, 16), true);
}

export const ID_PATTERN = /^[A-Za-z0-9_-]{22}$/;

// The signature covers the decoded nonce bytes.
export async function verifySignature(publicKey: string, nonce: string, signature: string): Promise<boolean> {
  try {
    const key = await crypto.subtle.importKey("raw", base64ToBytes(publicKey), { name: "Ed25519" }, false, ["verify"]);
    return await crypto.subtle.verify({ name: "Ed25519" }, key, base64ToBytes(signature), base64ToBytes(nonce));
  } catch {
    return false;
  }
}
