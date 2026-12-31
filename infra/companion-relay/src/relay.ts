// Routing core of the companion relay, kept free of Cloudflare runtime imports
// so it runs under plain vitest. `index.ts` wires it into a Durable Object.
//
// The relay never sees plaintext: frames are end-to-end encrypted between the
// desktop and each phone. It only authenticates sockets, forwards frames, and
// sends push notifications that carry a thread or terminal title at most,
// never message content.

import { base64ToBytes, bytesToBase64, idForPublicKey, verifySignature } from "./crypto";
import { DEVICE_ID_PATTERN, DesktopIndex, Entitlements } from "./entitlements";
import {
  CLOSE_PAIRING_DONE, CLOSE_REPLACED, CLOSE_REVOKED, CLOSE_SUBSCRIPTION_REQUIRED, CLOSE_UNAUTHORIZED,
  DESKTOP_GRACE_MS, MAX_DEVICES, MAX_HELD_BYTES, MAX_HELD_FRAMES, MAX_MESSAGE_BYTES, MAX_PAIRING_SECONDS,
  PUSHES_PER_HOUR, PUSH_TEXT, STALE_SOCKET_MS, SWEEP_INTERVAL_MS, TITLED_PUSH_TEXT,
  type Attachment, type CloseInfo, type DeviceRecord, type RelayEnv, type RelayState, type Role, type Socket,
} from "./protocol";

export { DEVICE_ID_PATTERN };

const MESSAGES_PER_SECOND = 50;
const MESSAGE_BURST = 200;
const MAX_PAIRING_MESSAGES = 3;
const EXPO_PUSH_URL = "https://exp.host/--/api/v2/push/send";

// Lathe caps titles at 100 characters; anything longer is cut, not rejected.
const MAX_PUSH_TITLE = 100;

// A terminal push names a terminal; every other kind names a thread.
const TERMINAL_KINDS = new Set(["terminal_input"]);

type Message = Record<string, unknown> & { type?: unknown };

/** Runs `run` after `ms`; the Durable Object passes `setTimeout`, tests a fake clock. */
export type Schedule = (ms: number, run: () => void) => { cancel(): void };

const realSchedule: Schedule = (ms, run) => {
  const timer = setTimeout(run, ms);
  return {
    cancel: () => {
      clearTimeout(timer);
    },
  };
};

function text(message: Message, key: string, limit = 4096): string | undefined {
  const value = message[key];
  return typeof value === "string" && value.length <= limit ? value : undefined;
}

// Sockets that don't report a state (the tests' fakes) count as open.
function isOpen(socket: Socket): boolean {
  return socket.readyState === undefined || socket.readyState === 1;
}

function send(socket: Socket, message: Record<string, unknown>): void {
  try {
    socket.send(JSON.stringify(message));
  } catch {
    // The peer went away between lookup and send; its close handler cleans up.
  }
}

export class Relay {
  private buckets = new WeakMap<Socket, { tokens: number; at: number }>();
  private entitlements: Entitlements;
  private index: DesktopIndex;
  // Set while a desktop that just dropped may still come back (DESKTOP_GRACE_MS).
  // A pending timer keeps the Durable Object from hibernating, so this memory
  // lasts as long as the grace does.
  private grace: { cancel(): void } | null = null;
  private desktopLeftAt = 0;
  private held: { socket: Socket; frame: Record<string, unknown>; bytes: number }[] = [];

  constructor(
    private state: RelayState,
    private env: RelayEnv,
    private desktopId: string,
    private now: () => number = Date.now,
    private fetcher: typeof fetch = (...args) => fetch(...args),
    private schedule: Schedule = realSchedule,
  ) {
    this.entitlements = new Entitlements(env, now, fetcher);
    this.index = new DesktopIndex(env.SUBSCRIPTIONS);
  }

  // The subscription ended: the device's sockets close the same way a
  // connect without a subscription does.
  expireDevice(deviceId: string): void {
    for (const phone of this.state.getWebSockets("phone")) {
      if (this.attachment(phone).id === deviceId) phone.close(CLOSE_SUBSCRIPTION_REQUIRED, "subscription required");
    }
  }

  // Called once the Durable Object has accepted the socket.
  open(socket: Socket, role: Role, id: string): void {
    const nonce = bytesToBase64(crypto.getRandomValues(new Uint8Array(32)));
    const attachment: Attachment = { role, id, nonce, authed: false, connectedAt: this.now() };
    if (role === "pairing") attachment.pairingMessages = 0;
    socket.serializeAttachment(attachment);
    if (role === "pairing") return;
    send(socket, { type: "challenge", nonce: attachment.nonce });
  }

  async pairingOpen(): Promise<boolean> {
    const until = await this.state.storage.get<number>("pairing_until");
    return until !== undefined && until > this.now();
  }

  async message(socket: Socket, raw: string | ArrayBuffer): Promise<void> {
    if (typeof raw !== "string" || raw.length > MAX_MESSAGE_BYTES) {
      socket.close(1009, "message too large");
      return;
    }
    if (!this.takeToken(socket)) {
      socket.close(1008, "rate limited");
      return;
    }
    let parsed: unknown;
    try {
      parsed = JSON.parse(raw);
    } catch {
      socket.close(1007, "invalid json");
      return;
    }
    if (typeof parsed !== "object" || parsed === null) {
      socket.close(1007, "invalid message");
      return;
    }
    const message = parsed as Message;
    const attachment = socket.deserializeAttachment() as Attachment;
    if (attachment.role === "pairing") return this.pairingMessage(socket, attachment, message);
    if (!attachment.authed) return this.authenticate(socket, attachment, message);
    if (attachment.role === "desktop") return this.desktopMessage(socket, message);
    return this.phoneMessage(socket, attachment, message);
  }

  close(socket: Socket, info: CloseInfo = {}): void {
    this.socketGone(socket, info, true);
  }

  // `grace` is false for a desktop the sweep found silent: it has been gone for
  // over a minute already, so phones hear about it at once.
  private socketGone(socket: Socket, info: CloseInfo, grace: boolean): void {
    const attachment = socket.deserializeAttachment() as Attachment | null;
    if (!attachment?.authed) return;
    if (attachment.role === "phone") {
      this.toDesktop({ type: "presence", device_id: attachment.id, online: this.phoneOnline(attachment.id, socket) });
      return;
    }
    if (attachment.role !== "desktop") return;
    const pinged = this.state.getWebSocketAutoResponseTimestamp(socket)?.getTime() ?? null;
    console.log(
      `companion relay: desktop socket closed (code ${info.code ?? "none"}, reason "${info.reason ?? ""}", clean ${info.wasClean ?? "unknown"}${info.error ? `, error ${info.error}` : ""}), connected ${Math.round((this.now() - attachment.connectedAt) / 1000)}s, last ping ${pinged === null ? "never" : `${Math.round((this.now() - pinged) / 1000)}s ago`}`,
    );
    if (this.desktopOnline(socket)) return;
    this.desktopLeftAt = this.now();
    if (!grace) {
      this.graceOver();
      return;
    }
    this.grace?.cancel();
    this.grace = this.schedule(DESKTOP_GRACE_MS, () => {
      this.graceOver();
    });
  }

  // The desktop didn't come back in time: phones learn it's offline, and the
  // frames they sent meanwhile are turned away as they would have been at once.
  private graceOver(): void {
    this.grace?.cancel();
    this.grace = null;
    if (this.desktopOnline()) return;
    for (const phone of this.authedSockets("phone")) send(phone, { type: "desktop_status", online: false });
    for (const { socket } of this.held.splice(0)) this.reject(socket, "desktop_offline");
  }

  private hold(socket: Socket, frame: Record<string, unknown>): boolean {
    const bytes = JSON.stringify(frame).length;
    const total = this.held.reduce((sum, held) => sum + held.bytes, 0);
    if (this.held.length >= MAX_HELD_FRAMES || total + bytes > MAX_HELD_BYTES) return false;
    this.held.push({ socket, frame, bytes });
    return true;
  }

  // Runs from the Durable Object alarm. A dead socket never sends a close
  // frame, so without this its device would stay online forever.
  async sweep(): Promise<void> {
    for (const role of ["phone", "desktop"] as const) {
      for (const socket of this.authedSockets(role)) {
        if (this.isLive(socket)) continue;
        const pinged = this.state.getWebSocketAutoResponseTimestamp(socket)?.getTime() ?? null;
        console.log(
          `companion relay: closing a silent ${role} socket (${this.attachment(socket).id}), connected at ${this.attachment(socket).connectedAt}, last ping ${pinged}, now ${this.now()}`,
        );
        try {
          socket.close(1001, "connection timed out");
        } catch {
          // Already gone.
        }
        // The runtime doesn't report a close the relay started itself.
        this.socketGone(socket, { code: 1001, reason: "connection timed out" }, false);
        // A peer that vanished never answers the close, so the runtime keeps
        // listing the socket; marking it unauthenticated keeps later sweeps
        // and routing from treating it as a connection again.
        try {
          socket.serializeAttachment({ ...this.attachment(socket), authed: false });
        } catch {
          // Already gone.
        }
      }
    }
    await this.scheduleSweep();
  }

  private async scheduleSweep(): Promise<void> {
    const hasSockets = this.authedSockets("phone").length > 0 || this.authedSockets("desktop").length > 0;
    if (!hasSockets) return;
    if ((await this.state.storage.getAlarm()) !== null) return;
    await this.state.storage.setAlarm(this.now() + SWEEP_INTERVAL_MS);
  }

  private isLive(socket: Socket): boolean {
    const pinged = this.state.getWebSocketAutoResponseTimestamp(socket)?.getTime() ?? 0;
    const lastHeard = Math.max(pinged, this.attachment(socket).connectedAt);
    return this.now() - lastHeard < STALE_SOCKET_MS;
  }

  private async authenticate(socket: Socket, attachment: Attachment, message: Message): Promise<void> {
    const signature = text(message, "signature", 256);
    if (message.type !== "auth" || !signature) {
      socket.close(CLOSE_UNAUTHORIZED, "authentication required");
      return;
    }
    let publicKey: string | undefined;
    if (attachment.role === "desktop") {
      publicKey = text(message, "public_key", 128);
      if (!publicKey || (await idForPublicKey(base64ToBytes(publicKey))) !== this.desktopId) {
        socket.close(CLOSE_UNAUTHORIZED, "key does not match desktop id");
        return;
      }
    } else {
      publicKey = (await this.state.storage.get<DeviceRecord>(`device:${attachment.id}`))?.sign_pk;
      if (!publicKey) {
        socket.close(CLOSE_UNAUTHORIZED, "device not paired");
        return;
      }
    }
    if (!(await verifySignature(publicKey, attachment.nonce, signature))) {
      socket.close(CLOSE_UNAUTHORIZED, "bad signature");
      return;
    }
    // Pairing is free; everything after it needs a subscription.
    if (attachment.role === "phone" && !(await this.entitlements.allows(attachment.id))) {
      socket.close(CLOSE_SUBSCRIPTION_REQUIRED, "subscription required");
      return;
    }

    attachment.authed = true;
    socket.serializeAttachment(attachment);
    await this.scheduleSweep();
    if (attachment.role === "desktop") {
      for (const other of this.authedSockets("desktop")) {
        if (other !== socket) other.close(CLOSE_REPLACED, "replaced by a newer connection");
      }
      send(socket, { type: "auth_ok" });
      const away = this.desktopLeftAt ? `${Math.round((this.now() - this.desktopLeftAt) / 1000)}s after the last one ended` : "first since the relay woke";
      console.log(`companion relay: desktop connected, ${away}, ${this.held.length} frame(s) held`);
      this.grace?.cancel();
      this.grace = null;
      for (const phone of this.authedSockets("phone")) send(phone, { type: "desktop_status", online: true });
      const livePhones = this.authedSockets("phone").filter((phone) => this.isLive(phone));
      for (const device_id of new Set(livePhones.map((phone) => this.attachment(phone).id))) {
        send(socket, { type: "presence", device_id, online: true });
      }
      // After presence, which tells Lathe the phone's frame count starts again
      // for this connection, so it takes them.
      for (const { socket: phone, frame } of this.held.splice(0)) {
        if (this.state.getWebSockets("phone").includes(phone) && isOpen(phone)) send(socket, { ...frame, device_id: this.attachment(phone).id });
      }
    } else {
      send(socket, { type: "auth_ok" });
      // A desktop in its grace period is about to be back; calling it offline
      // would only flash a banner.
      send(socket, { type: "desktop_status", online: this.desktopOnline() || this.grace !== null });
      this.toDesktop({ type: "presence", device_id: attachment.id, online: true });
    }
  }

  private async desktopMessage(socket: Socket, message: Message): Promise<void> {
    const storage = this.state.storage;
    switch (message.type) {
      case "frame": {
        const frame = this.frame(message);
        if (!frame) {
          this.reject(socket, "invalid_frame");
          return;
        }
        const deviceId = text(message, "device_id", 64);
        if (!deviceId) {
          this.reject(socket, "invalid_frame");
          return;
        }
        const phones = this.authedSockets("phone").filter((phone) => this.attachment(phone).id === deviceId);
        const pairings = this.state.getWebSockets("pairing").filter((pairing) => this.attachment(pairing).id === deviceId);
        if (phones.length === 0 && pairings.length === 0) {
          this.reject(socket, "recipient_offline", { device_id: deviceId });
          return;
        }
        for (const target of [...phones, ...pairings]) send(target, frame);
        // A frame to a pairing socket is the desktop's answer, which ends it.
        for (const pairing of pairings) pairing.close(CLOSE_PAIRING_DONE, "pairing finished");
        return;
      }
      case "pairing_open": {
        const seconds = Math.min(Math.max(Number(message.ttl_seconds) || 0, 0), MAX_PAIRING_SECONDS);
        await storage.put("pairing_until", this.now() + seconds * 1000);
        console.log(`companion relay: pairing opened for ${seconds}s`);
        return;
      }
      case "pairing_close": {
        await storage.delete("pairing_until");
        console.log("companion relay: pairing closed by the desktop");
        for (const pairing of this.state.getWebSockets("pairing")) pairing.close(CLOSE_PAIRING_DONE, "pairing closed");
        return;
      }
      case "authorize_device": {
        const deviceId = text(message, "device_id", 64);
        const signPk = text(message, "sign_pk", 128);
        const name = text(message, "name", 100) ?? "Phone";
        if (!deviceId || !DEVICE_ID_PATTERN.test(deviceId) || !signPk || base64ToBytes(signPk).length !== 32) {
          this.reject(socket, "invalid_device");
          return;
        }
        const devices = await storage.list<DeviceRecord>({ prefix: "device:" });
        if (!devices.has(`device:${deviceId}`) && devices.size >= MAX_DEVICES) {
          this.reject(socket, "too_many_devices");
          return;
        }
        await storage.put(`device:${deviceId}`, { device_id: deviceId, sign_pk: signPk, name });
        await this.index.add(deviceId, this.desktopId);
        return;
      }
      case "revoke_device": {
        const deviceId = text(message, "device_id", 64);
        if (!deviceId) {
          this.reject(socket, "invalid_device");
          return;
        }
        await storage.delete(`device:${deviceId}`);
        await this.index.remove(deviceId, this.desktopId);
        for (const phone of this.state.getWebSockets("phone")) {
          if (this.attachment(phone).id === deviceId) phone.close(CLOSE_REVOKED, "device revoked");
        }
        return;
      }
      case "list_devices": {
        const devices = await storage.list<DeviceRecord>({ prefix: "device:" });
        send(socket, {
          type: "devices",
          list: [...devices.values()].map((device) => ({
            device_id: device.device_id,
            name: device.name,
            online: this.phoneOnline(device.device_id),
            has_push: device.push_token !== undefined,
          })),
        });
        return;
      }
      case "push":
        return this.push(socket, message);
      default:
        this.reject(socket, "unknown_type");
        return;
    }
  }

  private async phoneMessage(socket: Socket, attachment: Attachment, message: Message): Promise<void> {
    switch (message.type) {
      case "frame": {
        const frame = this.frame(message);
        if (!frame) {
          this.reject(socket, "invalid_frame");
          return;
        }
        if (this.toDesktop({ ...frame, device_id: attachment.id })) return;
        if (this.grace && this.hold(socket, frame)) return;
        this.reject(socket, "desktop_offline");
        return;
      }
      case "register_push": {
        const token = text(message, "expo_push_token", 200);
        if (!token || !/^Expo(nent)?PushToken\[[^\]]+\]$/.test(token)) {
          this.reject(socket, "invalid_push_token");
          return;
        }
        const kinds = message.kinds;
        if (kinds !== undefined && (!Array.isArray(kinds) || kinds.some((kind) => typeof kind !== "string" || !(kind in PUSH_TEXT)))) {
          this.reject(socket, "invalid_push_kinds");
          return;
        }
        const key = `device:${attachment.id}`;
        const device = await this.state.storage.get<DeviceRecord>(key);
        if (device) {
          const updated: DeviceRecord = { ...device, push_token: token };
          if (kinds) updated.push_kinds = kinds as string[];
          else delete updated.push_kinds;
          await this.state.storage.put(key, updated);
        }
        return;
      }
      default:
        this.reject(socket, "unknown_type");
        return;
    }
  }

  private pairingMessage(socket: Socket, attachment: Attachment, message: Message): Promise<void> | void {
    attachment.pairingMessages = (attachment.pairingMessages ?? 0) + 1;
    socket.serializeAttachment(attachment);
    const ciphertext = text(message, "ciphertext", 8192);
    if (message.type !== "sealed" || !ciphertext || attachment.pairingMessages > MAX_PAIRING_MESSAGES) {
      socket.close(CLOSE_UNAUTHORIZED, "pairing sockets may only send a sealed request");
      return;
    }
    return this.pairingOpen().then((open) => {
      if (!open) {
        console.log(`companion relay: pairing request from ${attachment.id} arrived after pairing closed`);
        socket.close(CLOSE_PAIRING_DONE, "pairing is not open");
        return;
      }
      const desktops = this.authedSockets("desktop");
      console.log(
        `companion relay: pairing request from ${attachment.id}, ${desktops.length} desktop socket(s), open: ${desktops.filter(isOpen).length}`,
      );
      if (!this.toDesktop({ type: "sealed", device_id: attachment.id, ciphertext })) {
        this.reject(socket, "desktop_offline");
      }
    });
  }

  private async push(socket: Socket, message: Message): Promise<void> {
    const kind = text(message, "kind", 64);
    if (!kind || !(kind in PUSH_TEXT)) {
      this.reject(socket, "invalid_push_kind");
      return;
    }
    const hour = Math.floor(this.now() / 3_600_000);
    const window = (await this.state.storage.get<{ hour: number; count: number }>("push_window")) ?? { hour, count: 0 };
    const count = window.hour === hour ? window.count : 0;
    if (count >= PUSHES_PER_HOUR) {
      this.reject(socket, "push_rate_limited");
      return;
    }
    await this.state.storage.put("push_window", { hour, count: count + 1 });

    const isTerminal = TERMINAL_KINDS.has(kind);
    const target = isTerminal ? text(message, "terminal_id", 128) : text(message, "thread_id", 128);
    if (!target) {
      this.reject(socket, isTerminal ? "invalid_push_terminal" : "invalid_push_thread");
      return;
    }
    const to = text(message, "device_id", 64);
    // The thread's or terminal's title, which Lathe chose to show on the lock screen.
    const title = typeof message.title === "string" ? message.title.trim().slice(0, MAX_PUSH_TITLE) : "";
    const online = new Set(this.authedSockets("phone").map((phone) => this.attachment(phone).id));
    const candidates = [...(await this.state.storage.list<DeviceRecord>({ prefix: "device:" })).values()]
      .filter((device) => device.push_token && (!to || device.device_id === to))
      .filter((device) => !device.push_kinds || device.push_kinds.includes(kind))
      // A connected app already shows the update.
      .filter((device) => !online.has(device.device_id));
    // One device whose check fails (RevenueCat or KV) is left out, not every
    // device: a throw here used to drop the whole push.
    const allowed = await Promise.all(
      candidates.map((device) =>
        this.entitlements.allows(device.device_id).catch((error: unknown) => {
          console.error(`companion relay: subscription check for ${device.device_id} failed`, error);
          return false;
        }),
      ),
    );
    const devices = candidates.filter((_, index) => allowed[index]);
    if (devices.length === 0) return;

    const headers: Record<string, string> = { "Content-Type": "application/json", Accept: "application/json" };
    if (this.env.EXPO_ACCESS_TOKEN) headers.Authorization = `Bearer ${this.env.EXPO_ACCESS_TOKEN}`;
    const response = await this.fetcher(EXPO_PUSH_URL, {
      method: "POST",
      headers,
      body: JSON.stringify(devices.map((device) => ({
        to: device.push_token,
        ...(title ? { title, body: TITLED_PUSH_TEXT[kind] } : { body: PUSH_TEXT[kind] }),
        sound: "default",
        priority: "high",
        data: { desktop_id: this.desktopId, kind, ...(isTerminal ? { terminal_id: target } : { thread_id: target }) },
      }))),
    });
    if (!response.ok) {
      this.reject(socket, "push_failed", { status: response.status });
      return;
    }

    // Tickets come back in request order. A token Expo no longer recognizes
    // belongs to an uninstalled app, so it is dropped rather than retried.
    const tickets = ((await response.json()) as { data?: { status?: string; details?: { error?: string } }[] }).data ?? [];
    for (const [index, ticket] of tickets.entries()) {
      const device = devices.at(index);
      if (device && ticket.status === "error" && ticket.details?.error === "DeviceNotRegistered") {
        const updated: DeviceRecord = { ...device };
        delete updated.push_token;
        await this.state.storage.put(`device:${device.device_id}`, updated);
      }
    }
  }

  private frame(message: Message): Record<string, unknown> | undefined {
    const nonce = text(message, "nonce", 64);
    const ciphertext = text(message, "ciphertext", MAX_MESSAGE_BYTES);
    const seq = message.seq;
    if (!nonce || !ciphertext || typeof seq !== "number" || !Number.isSafeInteger(seq) || seq < 1) return undefined;
    return { type: "frame", seq, nonce, ciphertext };
  }

  private takeToken(socket: Socket): boolean {
    const now = this.now();
    const bucket = this.buckets.get(socket) ?? { tokens: MESSAGE_BURST, at: now };
    bucket.tokens = Math.min(MESSAGE_BURST, bucket.tokens + ((now - bucket.at) / 1000) * MESSAGES_PER_SECOND);
    bucket.at = now;
    this.buckets.set(socket, bucket);
    if (bucket.tokens < 1) return false;
    bucket.tokens -= 1;
    return true;
  }

  private attachment(socket: Socket): Attachment {
    return socket.deserializeAttachment() as Attachment;
  }

  private authedSockets(role: Role): Socket[] {
    return this.state.getWebSockets(role).filter((socket) => this.attachment(socket).authed);
  }

  // The newest open desktop socket. Older ones linger in the runtime's list
  // after being replaced or dropping without a close frame, and anything sent
  // to them is lost, which is how a phone's pairing request went missing.
  private desktopSocket(excluding?: Socket): Socket | undefined {
    return this.authedSockets("desktop")
      .filter((socket) => socket !== excluding && isOpen(socket))
      .sort((left, right) => this.attachment(right).connectedAt - this.attachment(left).connectedAt)[0];
  }

  private desktopOnline(excluding?: Socket): boolean {
    return this.authedSockets("desktop").some((socket) => socket !== excluding && isOpen(socket) && this.isLive(socket));
  }

  // Only live sockets count, so a stale socket left behind by an earlier
  // connection can't keep a phone that just left looking online.
  private phoneOnline(deviceId: string, excluding?: Socket): boolean {
    return this.authedSockets("phone").some(
      (socket) => socket !== excluding && this.attachment(socket).id === deviceId && isOpen(socket) && this.isLive(socket),
    );
  }

  private toDesktop(message: Record<string, unknown>): boolean {
    const desktop = this.desktopSocket();
    if (desktop) send(desktop, message);
    return desktop !== undefined;
  }

  private reject(socket: Socket, code: string, extra: Record<string, unknown> = {}): void {
    send(socket, { type: "error", code, ...extra });
  }
}
