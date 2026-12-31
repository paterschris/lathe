import { beforeEach, describe, expect, it } from "vitest";
import { PUSHES_PER_HOUR } from "./protocol";
import {
  state, desktop, fetcher, say, connectDesktop, pairPhone, connectPhone, disconnect, resetRelay,
} from "./relay-test-support";

beforeEach(resetRelay);

describe("push", () => {
  async function pushReady() {
    const desktopSocket = await connectDesktop();
    const phone = await pairPhone(desktopSocket);
    const phoneSocket = await connectPhone(phone);
    await say(phoneSocket, { type: "register_push", expo_push_token: "ExponentPushToken[abc]" });
    disconnect(phoneSocket);
    return { desktopSocket, phone };
  }

  it("sends generic text and routing data only", async () => {
    const { desktopSocket } = await pushReady();
    fetcher.mockResolvedValue(Response.json({ data: [{ status: "ok" }] }));
    await say(desktopSocket, { type: "push", kind: "needs_authorization", thread_id: "t1", body: "rm -rf ~" });
    const [, init] = fetcher.mock.calls[0];
    expect(JSON.parse(init.body)).toEqual([{
      to: "ExponentPushToken[abc]",
      body: "An agent needs your approval",
      sound: "default",
      priority: "high",
      data: { desktop_id: desktop.id, thread_id: "t1", kind: "needs_authorization" },
    }]);
  });

  it("skips devices with an authenticated socket", async () => {
    const desktopSocket = await connectDesktop();
    const phone = await pairPhone(desktopSocket);
    const phoneSocket = await connectPhone(phone);
    await say(phoneSocket, { type: "register_push", expo_push_token: "ExponentPushToken[abc]" });
    fetcher.mockImplementation(() => Promise.resolve(Response.json({ data: [{ status: "ok" }] })));
    await say(desktopSocket, { type: "push", kind: "finished", thread_id: "t1" });
    expect(fetcher).not.toHaveBeenCalled();
    disconnect(phoneSocket);
    await say(desktopSocket, { type: "push", kind: "finished", thread_id: "t1" });
    expect(fetcher).toHaveBeenCalledTimes(1);
  });

  it("pushes a terminal waiting for input with its terminal id", async () => {
    const { desktopSocket } = await pushReady();
    fetcher.mockImplementation(() => Promise.resolve(Response.json({ data: [{ status: "ok" }] })));
    await say(desktopSocket, { type: "push", kind: "terminal_input", terminal_id: "term1" });
    const [, init] = fetcher.mock.lastCall ?? [];
    const [sent] = JSON.parse(init.body);
    expect(sent.body).toBe("A terminal is waiting for input");
    expect(sent.data).toEqual({ desktop_id: desktop.id, kind: "terminal_input", terminal_id: "term1" });
    // A thread id doesn't stand in for the terminal.
    await say(desktopSocket, { type: "push", kind: "terminal_input", thread_id: "t1" });
    expect(desktopSocket.last()).toEqual({ type: "error", code: "invalid_push_terminal" });
  });

  it("puts the title Lathe sent above a shorter body", async () => {
    const { desktopSocket } = await pushReady();
    fetcher.mockImplementation(() => Promise.resolve(Response.json({ data: [{ status: "ok" }] })));
    await say(desktopSocket, { type: "push", kind: "finished", thread_id: "t1", title: "  Fix the login redirect  " });
    let [sent] = JSON.parse(fetcher.mock.lastCall?.[1].body);
    expect(sent.title).toBe("Fix the login redirect");
    expect(sent.body).toBe("Finished");
    expect(sent.data).toEqual({ desktop_id: desktop.id, kind: "finished", thread_id: "t1" });

    await say(desktopSocket, { type: "push", kind: "terminal_input", terminal_id: "term1", title: "x".repeat(300) });
    [sent] = JSON.parse(fetcher.mock.lastCall?.[1].body);
    expect(sent.title).toHaveLength(100);
    expect(sent.body).toBe("Waiting for input");

    // No title (or an older Lathe): the generic text, with no title.
    await say(desktopSocket, { type: "push", kind: "finished", thread_id: "t1", title: "   " });
    [sent] = JSON.parse(fetcher.mock.lastCall?.[1].body);
    expect(sent.title).toBeUndefined();
    expect(sent.body).toBe("An agent finished");
  });

  it("rejects unknown kinds", async () => {
    const { desktopSocket } = await pushReady();
    await say(desktopSocket, { type: "push", kind: "anything", thread_id: "t1" });
    expect(desktopSocket.last()).toEqual({ type: "error", code: "invalid_push_kind" });
    expect(fetcher).not.toHaveBeenCalled();
  });

  it("only pushes the kinds a phone asked for", async () => {
    const desktopSocket = await connectDesktop();
    const phone = await pairPhone(desktopSocket);
    let phoneSocket = await connectPhone(phone);
    await say(phoneSocket, { type: "register_push", expo_push_token: "ExponentPushToken[abc]", kinds: ["needs_authorization"] });
    disconnect(phoneSocket);
    fetcher.mockImplementation(() => Promise.resolve(Response.json({ data: [{ status: "ok" }] })));
    await say(desktopSocket, { type: "push", kind: "finished", thread_id: "t1" });
    expect(fetcher).not.toHaveBeenCalled();
    await say(desktopSocket, { type: "push", kind: "needs_authorization", thread_id: "t1" });
    expect(fetcher).toHaveBeenCalledTimes(1);

    // Registering again without kinds means every kind.
    phoneSocket = await connectPhone(phone);
    await say(phoneSocket, { type: "register_push", expo_push_token: "ExponentPushToken[abc]" });
    disconnect(phoneSocket);
    await say(desktopSocket, { type: "push", kind: "finished", thread_id: "t1" });
    expect(fetcher).toHaveBeenCalledTimes(2);

    phoneSocket = await connectPhone(phone);

    await say(phoneSocket, { type: "register_push", expo_push_token: "ExponentPushToken[abc]", kinds: ["bogus"] });
    expect(phoneSocket.last()).toEqual({ type: "error", code: "invalid_push_kinds" });
  });

  it("drops tokens Expo reports as unregistered", async () => {
    const { desktopSocket, phone } = await pushReady();
    fetcher.mockResolvedValue(Response.json({ data: [{ status: "error", details: { error: "DeviceNotRegistered" } }] }));
    await say(desktopSocket, { type: "push", kind: "finished", thread_id: "t1" });
    expect(state.data.get(`device:${phone.id}`)).not.toHaveProperty("push_token");
  });

  it("rate limits pushes per hour", async () => {
    const { desktopSocket } = await pushReady();
    fetcher.mockImplementation(() => Promise.resolve(Response.json({ data: [{ status: "ok" }] })));
    for (let index = 0; index < PUSHES_PER_HOUR; index++) {
      await say(desktopSocket, { type: "push", kind: "finished", thread_id: "t1" });
    }
    await say(desktopSocket, { type: "push", kind: "finished", thread_id: "t1" });
    expect(desktopSocket.last()).toEqual({ type: "error", code: "push_rate_limited" });
    expect(fetcher).toHaveBeenCalledTimes(PUSHES_PER_HOUR);
  });
});
