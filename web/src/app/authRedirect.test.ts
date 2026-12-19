import { QueryClient } from "@tanstack/react-query";
import { describe, expect, it, vi } from "vitest";
import { keys } from "../api/keys";
import { keepOwnDrafts, redirectToSignIn } from "./authRedirect";

describe("redirectToSignIn", () => {
  it("drops the cached session and returns to the place afterwards", async () => {
    const client = new QueryClient();
    client.setQueryData(keys.session(), { human: null, authenticated: true });
    const navigate = vi.fn(() => Promise.resolve());
    await redirectToSignIn(
      client,
      { pathname: "/p/demo/board", href: "/p/demo/board?agent=a" },
      navigate,
    );
    expect(client.getQueryData(keys.session())).toBeUndefined();
    expect(navigate).toHaveBeenCalledWith(
      "/sign-in?redirect=%2Fp%2Fdemo%2Fboard%3Fagent%3Da",
    );
  });

  it("clears the rest of the cache only once the sign-in screen shows", async () => {
    const client = new QueryClient();
    client.setQueryData(keys.session(), { human: "ana", authenticated: true });
    client.setQueryData(keys.board("demo"), { tasks: [] });
    const seen: unknown[] = [];
    await redirectToSignIn(
      client,
      { pathname: "/p/demo/board", href: "/p/demo/board" },
      () => {
        seen.push(
          client.getQueryData(keys.session()),
          client.getQueryData(keys.board("demo")),
        );
        return Promise.resolve();
      },
    );
    expect(seen).toEqual([undefined, { tasks: [] }]);
    expect(client.getQueryData(keys.board("demo"))).toBeUndefined();
  });

  it("keeps the person's unsent main drafts and drops every read and write of the session", async () => {
    const client = new QueryClient();
    const draft = keys.mainDraft("demo", "ana", null);
    client.setQueryData(draft, { text: "Ship it", request: { key: "k-1" } });
    client.setQueryData(keys.mainThreads("demo"), { items: [] });
    client.getMutationCache().build(client, { mutationKey: draft });
    await redirectToSignIn(
      client,
      { pathname: "/p/demo/messages", href: "/p/demo/messages?main=1" },
      () => Promise.resolve(),
    );
    expect(client.getQueryData(draft)).toEqual({
      text: "Ship it",
      request: { key: "k-1" },
    });
    expect(client.getQueryData(keys.mainThreads("demo"))).toBeUndefined();
    expect(client.getMutationCache().getAll()).toHaveLength(0);
  });

  it("does nothing on the sign-in screen", async () => {
    const client = new QueryClient();
    client.setQueryData(keys.session(), { human: null, authenticated: false });
    client.setQueryData(keys.board("demo"), { tasks: [] });
    const navigate = vi.fn(() => Promise.resolve());
    await redirectToSignIn(
      client,
      { pathname: "/sign-in", href: "/sign-in?redirect=%2Fprojects" },
      navigate,
    );
    expect(navigate).not.toHaveBeenCalled();
    expect(client.getQueryData(keys.session())).toBeDefined();
    expect(client.getQueryData(keys.board("demo"))).toBeDefined();
  });
});

describe("keepOwnDrafts", () => {
  it("drops another person's drafts after a different sign-in and keeps the person's own", () => {
    const client = new QueryClient();
    const ana = keys.mainDraft("demo", "ana", null);
    const anaReply = keys.mainDraft("other", "ana", "m-4");
    const bob = keys.mainDraft("demo", "bob", null);
    client.setQueryData(ana, { text: "Ana's words" });
    client.setQueryData(anaReply, { text: "Ana's reply" });
    client.setQueryData(bob, { text: "Bob's words" });
    keepOwnDrafts(client, "bob");
    expect(client.getQueryData(ana)).toBeUndefined();
    expect(client.getQueryData(anaReply)).toBeUndefined();
    expect(client.getQueryData(bob)).toEqual({ text: "Bob's words" });
  });

  it("drops every draft when the sign-in names nobody", () => {
    const client = new QueryClient();
    const ana = keys.mainDraft("demo", "ana", null);
    client.setQueryData(ana, { text: "Ana's words" });
    keepOwnDrafts(client, null);
    expect(client.getQueryData(ana)).toBeUndefined();
  });
});
