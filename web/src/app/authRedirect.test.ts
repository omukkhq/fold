import { QueryClient } from "@tanstack/react-query";
import { describe, expect, it, vi } from "vitest";
import { keys } from "../api/keys";
import { redirectToSignIn } from "./authRedirect";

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
