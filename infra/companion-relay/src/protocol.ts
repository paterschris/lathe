import type { EntitlementEnv } from "./entitlements";

export const MAX_MESSAGE_BYTES = 256 * 1024;
export const MAX_DEVICES = 10;
export const MAX_PAIRING_SECONDS = 300;
// Clients ping every 30 seconds. Two missed pings plus slack means the socket
// is dead even if no close frame ever arrived, which is how a suspended or
// killed phone app usually leaves.
export const STALE_SOCKET_MS = 75_000;
export const SWEEP_INTERVAL_MS = 60_000;
export const PUSHES_PER_HOUR = 60;
// Lathe's connection drops every few minutes and comes back a second or two
// later. For this long, phones aren't told the desktop left, and the frames they
// send wait for it instead of being turned away.
export const DESKTOP_GRACE_MS = 5_000;
export const MAX_HELD_FRAMES = 20;
export const MAX_HELD_BYTES = 512 * 1024;

// Close codes, as the app's protocol doc defines them.
export const CLOSE_PAIRING_DONE = 4000;
export const CLOSE_UNAUTHORIZED = 4401;
export const CLOSE_SUBSCRIPTION_REQUIRED = 4402;
export const CLOSE_REVOKED = 4403;
// Desktop only: a newer connection with the same identity took over.
export const CLOSE_REPLACED = 4409;

export const PUSH_TEXT: Record<string, string> = {
  needs_authorization: "An agent needs your approval",
  needs_input: "An agent is waiting for your answer",
  finished: "An agent finished",
  error: "An agent stopped with an error",
  terminal_input: "A terminal is waiting for input",
};

// The body under a thread or terminal title, which already says which one.
export const TITLED_PUSH_TEXT: Record<string, string> = {
  needs_authorization: "Needs your approval",
  needs_input: "Waiting for your answer",
  finished: "Finished",
  error: "Stopped with an error",
  terminal_input: "Waiting for input",
};

export type Role = "desktop" | "phone" | "pairing";

export interface Attachment {
  role: Role;
  // Device id for phones and pairing sockets, the desktop id for the desktop.
  id: string;
  nonce: string;
  authed: boolean;
  connectedAt: number;
  pairingMessages?: number;
}

export interface Socket {
  // WebSocket.READY_STATE_OPEN (1) once open; a socket the relay closed stays
  // listed while it waits for the peer's close frame.
  readyState?: number;
  send(message: string): void;
  close(code?: number, reason?: string): void;
  serializeAttachment(value: unknown): void;
  deserializeAttachment(): unknown;
}

export interface Storage {
  get<T>(key: string): Promise<T | undefined>;
  put(key: string, value: unknown): Promise<void>;
  delete(key: string): Promise<boolean>;
  list<T>(options: { prefix: string }): Promise<Map<string, T>>;
  getAlarm(): Promise<number | null>;
  setAlarm(scheduledTime: number): Promise<void>;
}

export interface RelayState {
  getWebSockets(tag?: string): Socket[];
  // When the runtime last answered this socket's ping on the relay's behalf.
  getWebSocketAutoResponseTimestamp(socket: Socket): Date | null;
  storage: Storage;
}

export interface RelayEnv extends EntitlementEnv {
  EXPO_ACCESS_TOKEN?: string;
}

export interface DeviceRecord {
  device_id: string;
  sign_pk: string;
  name: string;
  push_token?: string;
  // Omitted means every kind.
  push_kinds?: string[];
}

/** How a socket closed, as the runtime reports it. Only logged. */
export interface CloseInfo {
  code?: number;
  reason?: string;
  wasClean?: boolean;
  error?: string;
}
