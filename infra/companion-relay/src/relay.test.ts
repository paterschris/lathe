import { beforeEach, describe, expect, it } from "vitest";
import { bytesToBase64 } from "./crypto";
import { pairPage } from "./pair-page";
import {
  MAX_DEVICES, STALE_SOCKET_MS, SWEEP_INTERVAL_MS, DESKTOP_GRACE_MS, MAX_HELD_FRAMES, CLOSE_PAIRING_DONE,
  CLOSE_UNAUTHORIZED, CLOSE_REVOKED, CLOSE_REPLACED, type Attachment,
} from "./protocol";
import {
  FakeSocket, identity, state, relay, desktop, now, advance, elapse, connect, say, nonceOf, connectDesktop,
  pairPhone, connectPhone, frame, disconnect, resetRelay,
} from "./relay-test-support";

beforeEach(resetRelay);

describe("authentication", () => {
  it("accepts a desktop that signs the challenge with the key behind its id", async () => {
    const socket = await connectDesktop();
    expect(socket.types()).toEqual(["challenge", "auth_ok"]);
    expect(socket.closed).toBeUndefined();
  });

  it("rejects a desktop key that does not hash to the desktop id", async () => {
    const impostor = await identity();
    const socket = connect("desktop", desktop.id);
    await say(socket, { type: "auth", public_key: impostor.publicKey, signature: await impostor.sign(nonceOf(socket)) });
    expect(socket.closed?.code).toBe(CLOSE_UNAUTHORIZED);
  });

  it("rejects a signature over a different nonce", async () => {
    const socket = connect("desktop", desktop.id);
    await say(socket, { type: "auth", public_key: desktop.publicKey, signature: await desktop.sign(bytesToBase64(new Uint8Array(32))) });
    expect(socket.closed?.code).toBe(CLOSE_UNAUTHORIZED);
  });

  it("rejects phones that were never paired", async () => {
    const stranger = await identity();
    const socket = connect("phone", "stranger1");
    await say(socket, { type: "auth", signature: await stranger.sign(nonceOf(socket)) });
    expect(socket.closed?.code).toBe(CLOSE_UNAUTHORIZED);
  });

  it("requires authentication before anything else", async () => {
    const socket = connect("desktop", desktop.id);
    await say(socket, frame);
    expect(socket.closed?.code).toBe(CLOSE_UNAUTHORIZED);
  });

  it("verifies the app's Ed25519 test vector", async () => {
    // From src/crypto/test-vectors.json in the app repo: the signature covers
    // the decoded nonce bytes.
    const publicKey = "TjDlN9oNdK3AZCssMw2ncymUxGBYXjmnCh3VEaYIxHs=";
    const nonce = "BwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyAhIiMkJSY=";
    const signature = "p8xLfysH/XDe+9UAfP/IW0t+cYeg1CLmZlovDbSluDGFkSeYaXmaki1hZwOhJx4jY5wehdLkX1RcympKrCDdCw==";
    const desktopSocket = await connectDesktop();
    await say(desktopSocket, { type: "authorize_device", device_id: "vectorphone", sign_pk: publicKey, name: "Vector" });
    const socket = connect("phone", "vectorphone");
    socket.serializeAttachment({ ...(socket.deserializeAttachment() as Attachment), nonce });
    await say(socket, { type: "auth", signature });
    expect(socket.types()).toEqual(["challenge", "auth_ok", "desktop_status"]);
  });

  it("replaces an older desktop connection", async () => {
    const first = await connectDesktop();
    const second = await connectDesktop();
    expect(first.closed?.code).toBe(CLOSE_REPLACED);
    expect(second.closed).toBeUndefined();
  });
});

describe("routing", () => {
  it("forwards frames both ways and tags phone frames with the sender", async () => {
    const desktopSocket = await connectDesktop();
    const phone = await pairPhone(desktopSocket);
    const phoneSocket = await connectPhone(phone);
    expect(phoneSocket.types()).toEqual(["challenge", "auth_ok", "desktop_status"]);
    expect(phoneSocket.last()).toEqual({ type: "desktop_status", online: true });
    expect(desktopSocket.last()).toEqual({ type: "presence", device_id: phone.id, online: true });

    await say(phoneSocket, frame);
    expect(desktopSocket.last()).toEqual({ ...frame, device_id: phone.id });

    await say(desktopSocket, { ...frame, device_id: phone.id });
    expect(phoneSocket.last()).toEqual(frame);
  });

  it("strips unknown fields from frames", async () => {
    const desktopSocket = await connectDesktop();
    const phoneSocket = await connectPhone(await pairPhone(desktopSocket));
    await say(phoneSocket, { ...frame, device_id: "spoofed", extra: true });
    expect(desktopSocket.last()).toEqual({ ...frame, device_id: (phoneSocket.deserializeAttachment() as Attachment).id });
  });

  it("tells each side when the other is offline", async () => {
    const desktopSocket = await connectDesktop();
    const phone = await pairPhone(desktopSocket);
    await say(desktopSocket, { ...frame, device_id: phone.id });
    expect(desktopSocket.last()).toEqual({ type: "error", code: "recipient_offline", device_id: phone.id });

    const phoneSocket = await connectPhone(phone);
    desktopSocket.close();
    relay.close(desktopSocket);
    advance(DESKTOP_GRACE_MS);
    expect(phoneSocket.last()).toEqual({ type: "desktop_status", online: false });
    await say(phoneSocket, frame);
    expect(phoneSocket.last()).toEqual({ type: "error", code: "desktop_offline" });
  });

  describe("while a dropped desktop may come back", () => {
    async function dropDesktop() {
      const desktopSocket = await connectDesktop();
      const phone = await pairPhone(desktopSocket);
      const phoneSocket = await connectPhone(phone);
      desktopSocket.close();
      relay.close(desktopSocket, { code: 1006, wasClean: false });
      return { phone, phoneSocket };
    }

    it("holds phone frames and hands them to the desktop when it's back, after presence", async () => {
      const { phone, phoneSocket } = await dropDesktop();
      await say(phoneSocket, frame);
      await say(phoneSocket, { ...frame, seq: 2 });
      expect(phoneSocket.types()).toEqual(["challenge", "auth_ok", "desktop_status"]);

      advance(1500);
      const back = await connectDesktop();
      expect(back.sent.slice(-3)).toEqual([
        { type: "presence", device_id: phone.id, online: true },
        { ...frame, device_id: phone.id },
        { ...frame, seq: 2, device_id: phone.id },
      ]);
      // The grace ended with the reconnect, so nothing more reaches the phone.
      advance(DESKTOP_GRACE_MS);
      expect(phoneSocket.types()).toEqual(["challenge", "auth_ok", "desktop_status", "desktop_status"]);
      expect(phoneSocket.last()).toEqual({ type: "desktop_status", online: true });
    });

    it("turns the frames away and reports the desktop offline once the grace runs out", async () => {
      const { phoneSocket } = await dropDesktop();
      await say(phoneSocket, frame);
      advance(DESKTOP_GRACE_MS - 1);
      expect(phoneSocket.last()).toEqual({ type: "desktop_status", online: true });
      advance(1);
      expect(phoneSocket.sent.slice(-2)).toEqual([
        { type: "desktop_status", online: false },
        { type: "error", code: "desktop_offline" },
      ]);
      await say(phoneSocket, frame);
      expect(phoneSocket.last()).toEqual({ type: "error", code: "desktop_offline" });
    });

    it("tells a phone that connects meanwhile that the desktop is online", async () => {
      const { phone } = await dropDesktop();
      const late = await connectPhone(phone);
      expect(late.last()).toEqual({ type: "desktop_status", online: true });
    });

    it("drops frames from a phone that left before the desktop came back", async () => {
      const { phone, phoneSocket } = await dropDesktop();
      await say(phoneSocket, frame);
      disconnect(phoneSocket);
      const back = await connectDesktop();
      expect(back.sent.filter((message) => message.type === "frame")).toEqual([]);
      expect(back.sent.some((message) => message.type === "presence" && message.device_id === phone.id)).toBe(false);
    });

    it("turns frames away at once when too many are waiting", async () => {
      const { phoneSocket } = await dropDesktop();
      for (let seq = 1; seq <= MAX_HELD_FRAMES; seq++) await say(phoneSocket, { ...frame, seq });
      expect(phoneSocket.types().filter((type) => type === "error")).toEqual([]);
      await say(phoneSocket, { ...frame, seq: MAX_HELD_FRAMES + 1 });
      expect(phoneSocket.last()).toEqual({ type: "error", code: "desktop_offline" });
    });
  });

  it("reports a phone going offline only when its last socket closes", async () => {
    const desktopSocket = await connectDesktop();
    const phone = await pairPhone(desktopSocket);
    const first = await connectPhone(phone);
    await connectPhone(phone);
    first.close();
    relay.close(first);
    expect(desktopSocket.last()).toEqual({ type: "presence", device_id: phone.id, online: true });
  });
});

describe("pairing", () => {
  it("forwards a sealed request only while pairing is open", async () => {
    const desktopSocket = await connectDesktop();
    const closed = connect("pairing", "phone0001");
    await say(closed, { type: "sealed", ciphertext: "YWJj" });
    expect(closed.closed?.code).toBe(CLOSE_PAIRING_DONE);

    await say(desktopSocket, { type: "pairing_open", ttl_seconds: 60 });
    const pairing = connect("pairing", "phone0002");
    expect(pairing.sent).toEqual([]);
    await say(pairing, { type: "sealed", ciphertext: "YWJj" });
    expect(desktopSocket.last()).toEqual({ type: "sealed", device_id: "phone0002", ciphertext: "YWJj" });

    await say(desktopSocket, { ...frame, device_id: "phone0002" });
    expect(pairing.last()).toEqual(frame);
    expect(pairing.closed?.code).toBe(CLOSE_PAIRING_DONE);

    elapse(61_000);
    expect(await relay.pairingOpen()).toBe(false);
  });

  it("caps the pairing window", async () => {
    const desktopSocket = await connectDesktop();
    await say(desktopSocket, { type: "pairing_open", ttl_seconds: 86_400 });
    elapse(301_000);
    expect(await relay.pairingOpen()).toBe(false);
  });

  it("only lets pairing sockets send sealed requests", async () => {
    await connectDesktop();
    const pairing = connect("pairing", "phone0001");
    await say(pairing, frame);
    expect(pairing.closed?.code).toBe(CLOSE_UNAUTHORIZED);
  });

  it("rejects malformed devices", async () => {
    const desktopSocket = await connectDesktop();
    const phone = await identity();
    await say(desktopSocket, { type: "authorize_device", device_id: "short", sign_pk: phone.publicKey });
    expect(desktopSocket.last()).toEqual({ type: "error", code: "invalid_device" });
    await say(desktopSocket, { type: "authorize_device", device_id: "phone0001", sign_pk: "YWJj" });
    expect(desktopSocket.last()).toEqual({ type: "error", code: "invalid_device" });
  });

  it("limits the number of paired devices", async () => {
    const desktopSocket = await connectDesktop();
    for (let index = 0; index < MAX_DEVICES; index++) await pairPhone(desktopSocket);
    await pairPhone(desktopSocket);
    expect(desktopSocket.last()).toEqual({ type: "error", code: "too_many_devices" });
  });

  it("revoking a device disconnects it and blocks it from reconnecting", async () => {
    const desktopSocket = await connectDesktop();
    const phone = await pairPhone(desktopSocket);
    const phoneSocket = await connectPhone(phone);
    await say(desktopSocket, { type: "revoke_device", device_id: phone.id });
    expect(phoneSocket.closed?.code).toBe(CLOSE_REVOKED);
    const again = await connectPhone(phone);
    expect(again.closed?.code).toBe(CLOSE_UNAUTHORIZED);
  });

  it("lists devices with presence and push state", async () => {
    const desktopSocket = await connectDesktop();
    const phone = await pairPhone(desktopSocket, "iPhone");
    const phoneSocket = await connectPhone(phone);
    await say(phoneSocket, { type: "register_push", expo_push_token: "ExponentPushToken[abc]" });
    await say(desktopSocket, { type: "list_devices" });
    expect(desktopSocket.last()).toEqual({
      type: "devices",
      list: [{ device_id: phone.id, name: "iPhone", online: true, has_push: true }],
    });
  });
});

describe("limits", () => {
  it("closes sockets that send oversized or malformed messages", async () => {
    const big = connect("desktop", desktop.id);
    await relay.message(big, "x".repeat(300 * 1024));
    expect(big.closed?.code).toBe(1009);
    const garbled = connect("desktop", desktop.id);
    await relay.message(garbled, "{not json");
    expect(garbled.closed?.code).toBe(1007);
  });

  it("closes sockets that flood messages", async () => {
    const socket = await connectDesktop();
    for (let index = 0; index < 250 && !socket.closed; index++) await say(socket, { type: "list_devices" });
    expect(socket.closed?.code).toBe(1008);
  });
});

describe("stale sockets", () => {
  // The runtime answers a ping without waking the relay; it only records when.
  const ping = (socket: FakeSocket) => { socket.lastPing = now; };

  it("reports a phone offline when its live socket closes and only a dead one remains", async () => {
    const desktopSocket = await connectDesktop();
    const phone = await pairPhone(desktopSocket);
    // iOS suspended the app before this socket's close frame went out.
    await connectPhone(phone);
    elapse(STALE_SOCKET_MS + 1000);
    const current = await connectPhone(phone);
    expect(desktopSocket.last()).toEqual({ type: "presence", device_id: phone.id, online: true });

    disconnect(current);
    expect(desktopSocket.last()).toEqual({ type: "presence", device_id: phone.id, online: false });
  });

  it("keeps a phone online while its sockets keep pinging", async () => {
    const desktopSocket = await connectDesktop();
    const phone = await pairPhone(desktopSocket);
    const first = await connectPhone(phone);
    const second = await connectPhone(phone);
    elapse(STALE_SOCKET_MS - 1000);
    ping(first);
    elapse(2000);
    disconnect(second);
    expect(desktopSocket.last()).toEqual({ type: "presence", device_id: phone.id, online: true });
  });

  it("sweeps a dead socket and tells the desktop the phone left", async () => {
    const desktopSocket = await connectDesktop();
    const phone = await pairPhone(desktopSocket);
    const phoneSocket = await connectPhone(phone);
    expect(state.alarm).toBe(now + SWEEP_INTERVAL_MS);

    // The desktop keeps pinging; the phone went silent without closing.
    elapse(STALE_SOCKET_MS + 1000);
    ping(desktopSocket);
    state.alarm = null;
    await relay.sweep();
    expect(phoneSocket.closed).toEqual({ code: 1001, reason: "connection timed out" });
    expect(desktopSocket.last()).toEqual({ type: "presence", device_id: phone.id, online: false });
    expect(desktopSocket.closed).toBeUndefined();
    // The desktop is still connected, so the sweep keeps running.
    expect(state.alarm).toBe(now + SWEEP_INTERVAL_MS);
  });

  it("tells phones a silent desktop is gone", async () => {
    const desktopSocket = await connectDesktop();
    const phone = await pairPhone(desktopSocket);
    const phoneSocket = await connectPhone(phone);
    elapse(STALE_SOCKET_MS + 1000);
    ping(phoneSocket);
    await relay.sweep();
    expect(desktopSocket.closed?.code).toBe(1001);
    expect(phoneSocket.last()).toEqual({ type: "desktop_status", online: false });
  });

  it("handles a dead socket once, even while the runtime still lists it", async () => {
    const desktopSocket = await connectDesktop();
    const phone = await pairPhone(desktopSocket);
    const phoneSocket = await connectPhone(phone);
    elapse(STALE_SOCKET_MS + 1000);
    ping(desktopSocket);
    await relay.sweep();
    // The peer never answered, so the runtime keeps listing it.
    phoneSocket.closed = undefined;
    desktopSocket.sent = [];
    elapse(SWEEP_INTERVAL_MS);
    ping(desktopSocket);
    await relay.sweep();
    expect(desktopSocket.sent).toEqual([]);
  });

  it("stops sweeping once nothing is connected", async () => {
    const desktopSocket = await connectDesktop();
    elapse(STALE_SOCKET_MS + 1000);
    state.alarm = null;
    await relay.sweep();
    expect(desktopSocket.closed?.code).toBe(1001);
    expect(state.alarm).toBeNull();
  });

  it("only lists live phones to a desktop that reconnects", async () => {
    const desktopSocket = await connectDesktop();
    const stale = await pairPhone(desktopSocket);
    const live = await pairPhone(desktopSocket);
    await connectPhone(stale);
    elapse(STALE_SOCKET_MS + 1000);
    await connectPhone(live);
    const reconnected = await connectDesktop();
    const presence = reconnected.sent.filter((message) => message.type === "presence");
    expect(presence).toEqual([{ type: "presence", device_id: live.id, online: true }]);
  });
});

describe("desktop routing", () => {
  it("delivers to the newest open desktop socket, not one left over", async () => {
    // A replaced or dropped connection the runtime still lists as closing.
    const old = await connectDesktop();
    (old as unknown as { readyState: number }).readyState = 2;
    old.closed = undefined;
    elapse(1000);
    const current = connect("desktop", desktop.id);
    (current as unknown as { readyState: number }).readyState = 1;
    await say(current, { type: "auth", public_key: desktop.publicKey, signature: await desktop.sign(nonceOf(current)) });
    old.closed = undefined;
    old.sent = [];

    await say(current, { type: "pairing_open", ttl_seconds: 60 });
    const pairing = connect("pairing", "newphone1");
    await say(pairing, { type: "sealed", ciphertext: "YWJj" });
    expect(current.last()).toEqual({ type: "sealed", device_id: "newphone1", ciphertext: "YWJj" });
    expect(old.sent).toEqual([]);
  });

  it("prefers the most recently connected of several open sockets", async () => {
    const first = await connectDesktop();
    elapse(1000);
    const second = connect("desktop", desktop.id);
    await say(second, { type: "auth", public_key: desktop.publicKey, signature: await desktop.sign(nonceOf(second)) });
    // Undo the replacement, as if the old one hadn't been closed yet.
    first.closed = undefined;
    first.sent = [];
    second.sent = [];
    await say(second, { type: "pairing_open", ttl_seconds: 60 });
    const pairing = connect("pairing", "newphone2");
    await say(pairing, { type: "sealed", ciphertext: "YWJj" });
    expect(second.last()).toEqual({ type: "sealed", device_id: "newphone2", ciphertext: "YWJj" });
    expect(first.sent).toEqual([]);
  });
});

describe("pairing link page", () => {
  it("is served without caching, referrers or outside resources", async () => {
    const response = pairPage();
    expect(response.headers.get("Cache-Control")).toBe("no-store");
    expect(response.headers.get("Referrer-Policy")).toBe("no-referrer");
    expect(response.headers.get("Content-Security-Policy")).toContain("default-src 'none'");
    const html = await response.text();
    expect(html).toContain("intent://pair?");
    expect(html).toContain("scheme=lathe-companion;package=com.lathe.companion;end");
    expect(html).toContain("lathe-companion://pair?");
    // The pairing details come from the fragment, which never reaches the server.
    expect(html).toContain("location.hash");
    expect(html).not.toMatch(/https?:\/\//);
  });
});
