// The account form under Settings ▸ Security (spec `change-credentials`,
// AC-12 to AC-14). Pure so it is unit-tested; SettingsAccount.svelte renders
// it.

export interface AccountForm {
  username: string;
  password: string;
  repeat: string;
}

export interface AccountFormState {
  /** Both password entries are filled in and differ. */
  mismatch: boolean;
  canSave: boolean;
}

export function accountFormState(form: AccountForm): AccountFormState {
  const mismatch = form.password !== form.repeat;
  return { mismatch, canSave: !mismatch && form.username.trim() !== "" };
}

/** The body of `PUT /api/v1/account`: the password only when one is typed. */
export function accountRequest(form: AccountForm): { username: string; password?: string } {
  const body: { username: string; password?: string } = { username: form.username.trim() };
  if (form.password !== "") body.password = form.password;
  return body;
}

/** The message key for an error code the server answered with. */
export function accountErrorKey(code: string | undefined): string {
  switch (code) {
    case "invalid_username":
      return "account.error_invalid_username";
    case "invalid_password":
      return "account.error_invalid_password";
    case "forbidden_principal":
      return "account.error_forbidden_principal";
    default:
      return "account.error_failed";
  }
}
