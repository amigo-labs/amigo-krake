// @vitest-environment happy-dom
import { describe, it, expect, vi, afterEach } from "vitest";
import { flushSync, mount, unmount } from "svelte";
import SettingsAccount from "../src/components/settings/SettingsAccount.svelte";
import { locale, translations } from "../src/lib/i18n";
import { authRequired } from "../src/lib/stores";
import { get } from "svelte/store";

// The account form under Settings ▸ Security (spec change-credentials,
// AC-12 to AC-14).

let app: ReturnType<typeof mount> | null = null;

function setup(lang: "en" | "de" = "en") {
  locale.set(lang);
  // The component writes the new username back into `config.server`.
  const config = { server: { bind: "0.0.0.0:1516", admin_username: "admin" } };
  document.body.innerHTML = "";
  app = mount(SettingsAccount, { target: document.body, props: { config } });
  flushSync();
  return { config };
}

const input = (name: string) => document.querySelector<HTMLInputElement>(`input[name="${name}"]`)!;
const save = () => document.querySelector<HTMLButtonElement>('button[type="submit"]')!;
const text = () => document.body.textContent ?? "";

function type(name: string, value: string) {
  const el = input(name);
  el.value = value;
  el.dispatchEvent(new Event("input", { bubbles: true }));
  flushSync();
}

function answer(status: number, body: unknown) {
  const fetchMock = vi.fn(async () => new Response(JSON.stringify(body), { status }));
  vi.stubGlobal("fetch", fetchMock);
  return fetchMock;
}

afterEach(() => {
  if (app) unmount(app);
  app = null;
  vi.unstubAllGlobals();
});

describe("the account form (AC-12)", () => {
  it("shows the current username, also in an editable field, and two password fields", () => {
    setup();
    expect(text()).toContain("admin");
    expect(input("username").value).toBe("admin");
    expect(input("new-password").type).toBe("password");
    expect(input("repeat-password").type).toBe("password");
  });

  it("cannot save while the two password entries differ", () => {
    setup();
    type("new-password", "new-password");
    type("repeat-password", "new-passwort");
    expect(save().disabled).toBe(true);
    expect(text()).toContain(translations.en["account.mismatch"]);
    type("repeat-password", "new-password");
    expect(save().disabled).toBe(false);
  });

  it("shows the server's refusal and keeps what was typed", async () => {
    setup();
    const fetchMock = answer(400, { error: "invalid_password" });
    type("new-password", "short");
    type("repeat-password", "short");
    save().click();
    await vi.waitFor(() => {
      flushSync();
      expect(text()).toContain(translations.en["account.error_invalid_password"]);
    });
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(input("new-password").value).toBe("short");
    expect(input("repeat-password").value).toBe("short");
  });
});

describe("saving a change (AC-13)", () => {
  it("shows success, empties both password fields and shows the new username", async () => {
    const { config } = setup();
    const fetchMock = answer(200, { username: "chief" });
    type("username", "  chief ");
    type("new-password", "new-password");
    type("repeat-password", "new-password");
    save().click();
    await vi.waitFor(() => {
      flushSync();
      expect(text()).toContain(translations.en["account.saved"]);
    });
    const [url, init] = fetchMock.mock.calls[0] as unknown as [string, RequestInit];
    expect(url).toBe("/api/v1/account");
    expect(init.method).toBe("PUT");
    expect(JSON.parse(init.body as string)).toEqual({ username: "chief", password: "new-password" });
    expect(input("new-password").value).toBe("");
    expect(input("repeat-password").value).toBe("");
    expect(input("username").value).toBe("chief");
    expect(config.server.admin_username).toBe("chief");
    expect(text()).toContain("chief");
    expect(get(authRequired)).toBe(false);
  });
});

describe("German texts (AC-14)", () => {
  it("renders the form in German", () => {
    setup("de");
    expect(text()).toContain(translations.de["account.title"]);
    expect(text()).toContain(translations.de["account.new_password"]);
  });
});
