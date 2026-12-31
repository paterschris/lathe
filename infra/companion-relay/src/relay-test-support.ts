import { vi } from "vitest";
import { base64ToBytes, bytesToBase64, idForPublicKey } from "./crypto";
import type { Attachment, RelayEnv, Role, Socket } from "./protocol";
import { Relay, type Schedule } from "./relay";

export class FakeSocket implements Socket {
  sent: Record<string, unknown>[] = [];
  closed?: { code?: number; reason?: string };
  // When the runtime last answered this socket's ping.
  lastPing: number | null = null;
  private attachment: unknown = null;
  constructor(public role: Role) {}
  send(message: string) { this.sent.push(JSON.parse(message)); }
  close(code?: number, reason?: string) { this.closed = { code, reason }; }
  serializeAttachment(value: unknown) { this.attachment = structuredClone(value); }
  deserializeAttachment() { return this.attachment; }
  last() { return this.sent.at(-1); }
  types() { return this.sent.map((message) => message.type); }
}

class FakeState {
  sockets: FakeSocket[] = [];
  data = new Map<string, unknown>();
  alarm: number | null = null;
  getWebSockets(tag?: string) {
    return this.sockets.filter((socket) => !socket.closed && (!tag || socket.role === tag));
  }
  getWebSocketAutoResponseTimestamp(socket: Socket) {
    const ping = (socket as FakeSocket).lastPing;
    return ping === null ? null : new Date(ping);
  }
  storage = {
    getAlarm: () => Promise.resolve(this.alarm),
    setAlarm: (time: number) => { this.alarm = time; return Promise.resolve(); },
    get: <T>(key: string) => Promise.resolve(structuredClone(this.data.get(key)) as T | undefined),
    put: (key: string, value: unknown) => { this.data.set(key, structuredClone(value)); return Promise.resolve(); },
    delete: (key: string) => Promise.resolve(this.data.delete(key)),
    list: <T>({ prefix }: { prefix: string }) =>
      Promise.resolve(new Map([...this.data].filter(([key]) => key.startsWith(prefix)) as [string, T][])),
  };
}

export interface Identity { publicKey: string; id: string; sign(nonce: string): Promise<string> }

export async function identity(): Promise<Identity> {
  const pair = (await crypto.subtle.generateKey({ name: "Ed25519" }, true, ["sign", "verify"])) as CryptoKeyPair;
  const raw = new Uint8Array(await crypto.subtle.exportKey("raw", pair.publicKey));
  return {
    publicKey: bytesToBase64(raw),
    id: await idForPublicKey(raw),
    async sign(nonce) {
      const data = base64ToBytes(nonce);
      return bytesToBase64(new Uint8Array(await crypto.subtle.sign({ name: "Ed25519" }, pair.privateKey, data)));
    },
  };
}

export let state: FakeState;
export let relay: Relay;
export let desktop: Identity;
export let now: number;
export let fetcher: ReturnType<typeof vi.fn>;
// Timers the relay scheduled, run by `advance`.
let timers: { at: number; run: () => void; cancelled: boolean }[];
const schedule: Schedule = (ms, run) => {
  const timer = { at: now + ms, run, cancelled: false };
  timers.push(timer);
  return { cancel: () => { timer.cancelled = true; } };
};
/** Moves the clock without running the relay's timers. */
export function elapse(ms: number) {
  now += ms;
}

/** Moves the clock and runs the timers that came due. */
export function advance(ms: number) {
  now += ms;
  for (const timer of timers.splice(0)) {
    if (timer.cancelled) continue;
    if (timer.at <= now) timer.run();
    else timers.push(timer);
  }
}

export function connect(role: Role, id: string): FakeSocket {
  const socket = new FakeSocket(role);
  state.sockets.push(socket);
  relay.open(socket, role, id);
  return socket;
}

export async function say(socket: FakeSocket, message: Record<string, unknown>) {
  await relay.message(socket, JSON.stringify(message));
}

export function nonceOf(socket: FakeSocket): string {
  return (socket.deserializeAttachment() as Attachment).nonce;
}

export async function connectDesktop(): Promise<FakeSocket> {
  const socket = connect("desktop", desktop.id);
  await say(socket, { type: "auth", public_key: desktop.publicKey, signature: await desktop.sign(nonceOf(socket)) });
  return socket;
}

// Phone ids are app-chosen, not derived from the key.
let nextPhone = 0;
export async function pairPhone(desktopSocket: FakeSocket, name = "Pixel"): Promise<Identity> {
  const phone = { ...(await identity()), id: `phone${String(++nextPhone).padStart(4, "0")}` };
  await say(desktopSocket, { type: "authorize_device", device_id: phone.id, sign_pk: phone.publicKey, name });
  return phone;
}

export async function connectPhone(phone: Identity): Promise<FakeSocket> {
  const socket = connect("phone", phone.id);
  await say(socket, { type: "auth", signature: await phone.sign(nonceOf(socket)) });
  return socket;
}

export const frame = { type: "frame", seq: 1, nonce: "bm9uY2U=", ciphertext: "c2VjcmV0" };

/** A fresh relay, desktop identity and clock. Every test file runs this before each test. */
export async function resetRelay() {
  state = new FakeState();
  desktop = await identity();
  now = 1_800_000_000_000;
  fetcher = vi.fn();
  timers = [];
  // The routing tests run with the subscription gate off, as local
  // development does. The gate has its own tests in subscription-gate.test.ts.
  relay = new Relay(state, { REVENUECAT_DISABLED: "1" }, desktop.id, () => now, fetcher as unknown as typeof fetch, schedule);
}

/** Swaps in a relay that checks subscriptions with `env`. */
export function gateRelay(env: RelayEnv) {
  relay = new Relay(state, env, desktop.id, () => now, fetcher as unknown as typeof fetch);
}

// The app backgrounded: the phone keeps its push token but has no socket.
export function disconnect(socket: FakeSocket) {
  socket.close(1000, "app backgrounded");
  relay.close(socket);
}
