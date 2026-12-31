import { beforeEach, describe, expect, it, vi } from "vitest";
import { OUTAGE_GRACE_MS, affectedDeviceIds, handleWebhook, type Kv } from "./entitlements";
import { CLOSE_UNAUTHORIZED, CLOSE_SUBSCRIPTION_REQUIRED } from "./protocol";
import {
  identity, relay, desktop, now, fetcher, elapse, connect, say, nonceOf, connectDesktop, pairPhone,
  connectPhone, frame, disconnect, resetRelay, gateRelay,
} from "./relay-test-support";

beforeEach(resetRelay);

describe("subscription gate", () => {
  const HOUR = 60 * 60 * 1000;
  const REVENUECAT = "https://api.revenuecat.com/v1/subscribers/";

  class FakeKv implements Kv {
    data = new Map<string, { value: string; expiresAt?: number }>();
    get(key: string): Promise<unknown> {
      const entry = this.data.get(key);
      if (!entry || (entry.expiresAt !== undefined && entry.expiresAt <= now)) return Promise.resolve(null);
      return Promise.resolve(JSON.parse(entry.value));
    }
    put(key: string, value: string, options?: { expirationTtl?: number }): Promise<void> {
      // As Workers KV does.
      const ttl = options?.expirationTtl;
      if (ttl !== undefined && !(ttl >= -2147483648 && ttl <= 2147483647)) {
        return Promise.reject(new TypeError("Value out of range. Must be between -2147483648 and 2147483647 (inclusive)."));
      }
      this.data.set(key, { value, expiresAt: options?.expirationTtl ? now + options.expirationTtl * 1000 : undefined });
      return Promise.resolve();
    }
    delete(key: string): Promise<void> {
      this.data.delete(key);
      return Promise.resolve();
    }
  }

  let kv: FakeKv;
  // What RevenueCat says for each device: an expiry (null for lifetime), "none", or a failure ("down" or "error").
  let subscriptions: Map<string, string | null>;
  let revenueCatCalls: string[];

  const env = () => ({ SUBSCRIPTIONS: kv, REVENUECAT_SECRET_KEY: "sk_test", REVENUECAT_WEBHOOK_AUTH: "Bearer hook-secret" });

  beforeEach(() => {
    kv = new FakeKv();
    subscriptions = new Map();
    revenueCatCalls = [];
    fetcher.mockImplementation((url: string, init?: RequestInit) => {
      if (!url.startsWith(REVENUECAT)) return Promise.resolve(Response.json({ data: [{ status: "ok" }] }));
      expect(new Headers(init?.headers).get("Authorization")).toBe("Bearer sk_test");
      const deviceId = decodeURIComponent(url.slice(REVENUECAT.length));
      revenueCatCalls.push(deviceId);
      const stored = subscriptions.get(deviceId);
      const state = stored === undefined ? "none" : stored;
      if (state === "down") return Promise.reject(new TypeError("network error"));
      if (state === "error") return Promise.resolve(new Response("unavailable", { status: 503 }));
      const entitlements = state === "none" ? {} : { lathe_companion_pro: { expires_date: state } };
      return Promise.resolve(Response.json({ subscriber: { entitlements } }));
    });
    gateRelay(env());
  });

  const inHours = (hours: number) => new Date(now + hours * HOUR).toISOString();

  it("lets an active subscription in and closes an inactive one with 4402", async () => {
    const desktopSocket = await connectDesktop();
    const subscribed = await pairPhone(desktopSocket);
    const unsubscribed = await pairPhone(desktopSocket);
    subscriptions.set(subscribed.id, inHours(24));

    const allowed = await connectPhone(subscribed);
    expect(allowed.types()).toEqual(["challenge", "auth_ok", "desktop_status"]);

    const refused = await connectPhone(unsubscribed);
    expect(refused.closed).toEqual({ code: CLOSE_SUBSCRIPTION_REQUIRED, reason: "subscription required" });
    expect(refused.types()).toEqual(["challenge"]);
    // A refused phone gets nothing forwarded and the desktop doesn't see it.
    await say(refused, frame);
    expect(desktopSocket.sent.filter((message) => message.device_id === unsubscribed.id)).toEqual([]);
  });

  it("checks the signature before the subscription", async () => {
    const desktopSocket = await connectDesktop();
    const phone = await pairPhone(desktopSocket);
    const socket = connect("phone", phone.id);
    await say(socket, { type: "auth", signature: await (await identity()).sign(nonceOf(socket)) });
    expect(socket.closed?.code).toBe(CLOSE_UNAUTHORIZED);
    expect(revenueCatCalls).toEqual([]);
  });

  it("lets in a lifetime grant that expires generations from now", async () => {
    const desktopSocket = await connectDesktop();
    const phone = await pairPhone(desktopSocket);
    subscriptions.set(phone.id, "2226-01-01T00:00:00Z");
    expect((await connectPhone(phone)).types()).toContain("auth_ok");
    expect(kv.data.has(`last:${phone.id}`)).toBe(true);
  });

  it("still pushes to the other devices when one device's check fails", async () => {
    const desktopSocket = await connectDesktop();
    const good = await pairPhone(desktopSocket);
    const broken = await pairPhone(desktopSocket);
    for (const phone of [good, broken]) {
      subscriptions.set(phone.id, inHours(24));
      const socket = await connectPhone(phone);
      await say(socket, { type: "register_push", expo_push_token: `ExponentPushToken[${phone.id}]` });
      disconnect(socket);
    }
    // Both are cached now; drop the cache and make one device's lookup throw.
    kv.data.clear();
    const realGet = kv.get.bind(kv);
    kv.get = (key: string) => {
      if (key.endsWith(broken.id)) return Promise.reject(new Error("KV is having a bad day"));
      return realGet(key);
    };
    fetcher.mockClear();
    await say(desktopSocket, { type: "push", kind: "finished", thread_id: "t1" });
    const pushCall = fetcher.mock.calls.find(([url]) => !String(url).startsWith(REVENUECAT));
    expect(pushCall).toBeDefined();
    expect(JSON.parse(pushCall?.[1].body).map((message: { to: string }) => message.to)).toEqual([`ExponentPushToken[${good.id}]`]);
  });

  it("treats a missing expiry as lifetime access", async () => {
    const desktopSocket = await connectDesktop();
    const phone = await pairPhone(desktopSocket);
    subscriptions.set(phone.id, null);
    expect((await connectPhone(phone)).types()).toContain("auth_ok");
  });

  it("doesn't gate pairing", async () => {
    const desktopSocket = await connectDesktop();
    await say(desktopSocket, { type: "pairing_open", ttl_seconds: 60 });
    const pairing = connect("pairing", "newphone1");
    await say(pairing, { type: "sealed", ciphertext: "YWJj" });
    expect(desktopSocket.last()).toEqual({ type: "sealed", device_id: "newphone1", ciphertext: "YWJj" });
    expect(revenueCatCalls).toEqual([]);
  });

  it("caches active results for an hour and never caches inactive ones", async () => {
    const desktopSocket = await connectDesktop();
    const phone = await pairPhone(desktopSocket);

    await connectPhone(phone);
    await connectPhone(phone);
    expect(revenueCatCalls).toEqual([phone.id, phone.id]);

    // A purchase right after a 4402 is seen on the next attempt.
    subscriptions.set(phone.id, inHours(24 * 30));
    expect((await connectPhone(phone)).types()).toContain("auth_ok");
    expect((await connectPhone(phone)).types()).toContain("auth_ok");
    expect(revenueCatCalls).toHaveLength(3);

    elapse(HOUR + 1000);
    await connectPhone(phone);
    expect(revenueCatCalls).toHaveLength(4);
  });

  it("only rewrites the outage record when the expiry moves", async () => {
    const desktopSocket = await connectDesktop();
    const phone = await pairPhone(desktopSocket);
    subscriptions.set(phone.id, inHours(24 * 30));
    const writes = vi.spyOn(kv, "put");
    await connectPhone(phone);
    elapse(HOUR + 1000);
    await connectPhone(phone);
    expect(writes.mock.calls.map(([key]) => key)).toEqual([`last:${phone.id}`, `active:${phone.id}`, `active:${phone.id}`]);
  });

  it("doesn't cache past the expiry", async () => {
    const desktopSocket = await connectDesktop();
    const phone = await pairPhone(desktopSocket);
    subscriptions.set(phone.id, inHours(0.25));
    await connectPhone(phone);
    elapse(0.5 * HOUR);
    subscriptions.set(phone.id, "none");
    expect((await connectPhone(phone)).closed?.code).toBe(CLOSE_SUBSCRIPTION_REQUIRED);
  });

  describe("outages", () => {
    it("lets a device in within 24 hours of its last active result", async () => {
      const desktopSocket = await connectDesktop();
      const phone = await pairPhone(desktopSocket);
      subscriptions.set(phone.id, inHours(2));
      await connectPhone(phone);

      // The subscription lapsed an hour ago as far as the relay last knew,
      // and RevenueCat is down.
      elapse(3 * HOUR);
      subscriptions.set(phone.id, "down");
      expect((await connectPhone(phone)).types()).toContain("auth_ok");
      subscriptions.set(phone.id, "error");
      expect((await connectPhone(phone)).types()).toContain("auth_ok");
    });

    it("closes with 4402, never 4401, once the grace is over", async () => {
      const desktopSocket = await connectDesktop();
      const phone = await pairPhone(desktopSocket);
      subscriptions.set(phone.id, inHours(2));
      await connectPhone(phone);

      elapse(2 * HOUR + OUTAGE_GRACE_MS + 1000);
      subscriptions.set(phone.id, "down");
      expect((await connectPhone(phone)).closed?.code).toBe(CLOSE_SUBSCRIPTION_REQUIRED);
    });

    it("closes a device RevenueCat never confirmed", async () => {
      const desktopSocket = await connectDesktop();
      const phone = await pairPhone(desktopSocket);
      subscriptions.set(phone.id, "down");
      expect((await connectPhone(phone)).closed?.code).toBe(CLOSE_SUBSCRIPTION_REQUIRED);
    });

    it("forgets the grace once RevenueCat says the subscription ended", async () => {
      const desktopSocket = await connectDesktop();
      const phone = await pairPhone(desktopSocket);
      subscriptions.set(phone.id, inHours(2));
      await connectPhone(phone);
      elapse(3 * HOUR);
      subscriptions.set(phone.id, "none");
      await connectPhone(phone);
      subscriptions.set(phone.id, "down");
      expect((await connectPhone(phone)).closed?.code).toBe(CLOSE_SUBSCRIPTION_REQUIRED);
    });
  });

  describe("webhook", () => {
    let pending: Promise<unknown>[];
    let expired: [string, string][];

    function deliver(body: unknown, authorization = "Bearer hook-secret") {
      pending = [];
      return handleWebhook(
        new Request("https://relay/v1/revenuecat", {
          method: "POST",
          headers: { Authorization: authorization, "Content-Type": "application/json" },
          body: JSON.stringify(body),
        }),
        {
          env: env(),
          waitUntil: (promise) => pending.push(promise),
          expireOnDesktop(desktopId, deviceId) {
            expired.push([desktopId, deviceId]);
            if (desktopId === desktop.id) relay.expireDevice(deviceId);
            return Promise.resolve();
          },
        },
      );
    }

    beforeEach(() => {
      expired = [];
    });

    it("rejects a bad Authorization header", async () => {
      expect((await deliver({ event: { type: "EXPIRATION", app_user_id: "phone0001" } }, "Bearer wrong")).status).toBe(401);
      expect((await deliver({ event: {} }, "")).status).toBe(401);
    });

    it("clears the cache on any event, so the next connect asks RevenueCat", async () => {
      const desktopSocket = await connectDesktop();
      const phone = await pairPhone(desktopSocket);
      subscriptions.set(phone.id, inHours(24 * 30));
      await connectPhone(phone);
      expect(revenueCatCalls).toHaveLength(1);

      const response = await deliver({ event: { type: "CANCELLATION", app_user_id: phone.id } });
      expect(response.status).toBe(200);
      await Promise.all(pending);
      await connectPhone(phone);
      expect(revenueCatCalls).toHaveLength(2);
    });

    it("closes the device's open sockets with 4402 on EXPIRATION", async () => {
      const desktopSocket = await connectDesktop();
      const phone = await pairPhone(desktopSocket);
      const other = await pairPhone(desktopSocket);
      subscriptions.set(phone.id, inHours(1));
      subscriptions.set(other.id, inHours(1));
      const phoneSocket = await connectPhone(phone);
      const otherSocket = await connectPhone(other);

      subscriptions.set(phone.id, "none");
      expect((await deliver({ event: { type: "EXPIRATION", app_user_id: phone.id } })).status).toBe(200);
      await Promise.all(pending);
      expect(expired).toEqual([[desktop.id, phone.id]]);
      expect(phoneSocket.closed).toEqual({ code: CLOSE_SUBSCRIPTION_REQUIRED, reason: "subscription required" });
      expect(otherSocket.closed).toBeUndefined();
      // The outage grace doesn't bring an expired device back.
      subscriptions.set(phone.id, "down");
      expect((await connectPhone(phone)).closed?.code).toBe(CLOSE_SUBSCRIPTION_REQUIRED);
    });

    it("stops reaching a desktop once the device is revoked there", async () => {
      const desktopSocket = await connectDesktop();
      const phone = await pairPhone(desktopSocket);
      await say(desktopSocket, { type: "revoke_device", device_id: phone.id });
      await deliver({ event: { type: "EXPIRATION", app_user_id: phone.id } });
      await Promise.all(pending);
      expect(expired).toEqual([]);
    });

    it("collects every id a TRANSFER touches", () => {
      expect(
        affectedDeviceIds({
          type: "TRANSFER",
          app_user_id: "phone0001",
          original_app_user_id: "phone0002",
          aliases: ["phone0001", "phone0003", "$RCAnonymousID:abc"],
          transferred_from: ["phone0004"],
          transferred_to: ["phone0005"],
        }).sort(),
      ).toEqual(["phone0001", "phone0002", "phone0003", "phone0004", "phone0005"]);
    });
  });

  describe("push", () => {
    it("skips devices without an active subscription", async () => {
      const desktopSocket = await connectDesktop();
      const subscribed = await pairPhone(desktopSocket);
      const lapsed = await pairPhone(desktopSocket);
      subscriptions.set(subscribed.id, inHours(24));
      subscriptions.set(lapsed.id, inHours(24));
      for (const phone of [subscribed, lapsed]) {
        const socket = await connectPhone(phone);
        await say(socket, { type: "register_push", expo_push_token: `ExponentPushToken[${phone.id}]` });
        disconnect(socket);
      }
      subscriptions.set(lapsed.id, "none");
      await relay["entitlements"].forget([lapsed.id], true);
      revenueCatCalls = [];

      await say(desktopSocket, { type: "push", kind: "finished", thread_id: "t1" });
      const expo = fetcher.mock.calls.filter(([url]) => !String(url).startsWith(REVENUECAT));
      expect(JSON.parse(expo[0][1].body).map((message: { to: string }) => message.to)).toEqual([`ExponentPushToken[${subscribed.id}]`]);
      // The subscribed device came from the cache; only the lapsed one was looked up.
      expect(revenueCatCalls).toEqual([lapsed.id]);
    });
  });
});
