import { describe, it, expect } from "vitest";
import { accountRequest, accountErrorKey, accountFormState } from "../src/lib/account";
import { translations } from "../src/lib/i18n";

// The account form under Settings ▸ Security (spec change-credentials,
// AC-12, AC-14).

describe("accountFormState (AC-12)", () => {
  it("cannot save while the two password entries differ", () => {
    const s = accountFormState({ username: "admin", password: "new-password", repeat: "new-passwort" });
    expect(s.mismatch).toBe(true);
    expect(s.canSave).toBe(false);
  });

  it("can save once both entries match, or with no new password", () => {
    expect(accountFormState({ username: "admin", password: "abcdefgh", repeat: "abcdefgh" }).canSave).toBe(true);
    expect(accountFormState({ username: "chief", password: "", repeat: "" }).canSave).toBe(true);
  });

  it("cannot save with the username field cleared", () => {
    expect(accountFormState({ username: "   ", password: "", repeat: "" }).canSave).toBe(false);
  });
});

describe("accountRequest", () => {
  it("sends the username and a password only when one is typed", () => {
    expect(accountRequest({ username: "chief", password: "", repeat: "" })).toEqual({ username: "chief" });
    expect(accountRequest({ username: "chief", password: "abcdefgh", repeat: "abcdefgh" })).toEqual({
      username: "chief",
      password: "abcdefgh",
    });
  });
});

describe("accountErrorKey (AC-12, AC-14)", () => {
  it("has a message for every error code of the server, in English and German", () => {
    for (const code of ["invalid_username", "invalid_password", "invalid_body", "forbidden_principal", "other", undefined]) {
      const key = accountErrorKey(code);
      expect(key in translations.en, `${code} en`).toBe(true);
      expect(key in translations.de, `${code} de`).toBe(true);
    }
    expect(accountErrorKey("invalid_password")).not.toBe(accountErrorKey("invalid_username"));
  });
});
