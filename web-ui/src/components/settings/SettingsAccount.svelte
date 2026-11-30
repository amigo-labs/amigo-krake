<script lang="ts">
  import { untrack } from "svelte";
  import { ApiError, changeAccount, type AppConfig } from "../../lib/api";
  import { accountErrorKey, accountFormState, accountRequest } from "../../lib/account";
  import { locale, tr } from "../../lib/i18n";
  import Card from "@amigo-labs/krake-ui/components/Card.svelte";
  import Banner from "@amigo-labs/krake-ui/components/Banner.svelte";
  import Button from "@amigo-labs/krake-ui/components/Button.svelte";
  import Field from "@amigo-labs/krake-ui/components/Field.svelte";

  // Change the admin login (spec `change-credentials`, AC-12 to AC-14).
  let { config }: { config: Pick<AppConfig, "server"> } = $props();

  /** The username the last change stored, until the config shows it. */
  let changedTo = $state<string | null>(null);
  let current = $derived(changedTo ?? config.server.admin_username ?? "");
  // The field starts with the stored username and then belongs to the user.
  let username = $state(untrack(() => config.server.admin_username ?? ""));
  let password = $state("");
  let repeat = $state("");
  let saving = $state(false);
  let saved = $state(false);
  /** Message key of the last refusal, kept until the next attempt. */
  let errorKey = $state<string | null>(null);

  let form = $derived(accountFormState({ username, password, repeat }));

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    if (!form.canSave || saving) return;
    saving = true;
    saved = false;
    errorKey = null;
    try {
      const answer = await changeAccount(accountRequest({ username, password, repeat }));
      changedTo = answer.username;
      username = answer.username;
      config.server.admin_username = answer.username;
      password = "";
      repeat = "";
      saved = true;
    } catch (err) {
      errorKey = accountErrorKey(err instanceof ApiError ? err.body?.error : undefined);
    } finally {
      saving = false;
    }
  }
</script>

<Card padding="lg" class="mt-4">
  <form class="account" onsubmit={submit}>
    <h4 class="text-sm font-semibold account-title">{tr($locale, "account.title")}</h4>
    <p class="text-xs account-current">{tr($locale, "account.current", { username: current })}</p>
    <Field
      label={tr($locale, "account.username")}
      name="username"
      autocomplete="username"
      required
      bind:value={username}
    />
    <Field
      label={tr($locale, "account.new_password")}
      name="new-password"
      type="password"
      autocomplete="new-password"
      hint={tr($locale, "account.password_hint")}
      bind:value={password}
    />
    <Field
      label={tr($locale, "account.repeat_password")}
      name="repeat-password"
      type="password"
      autocomplete="new-password"
      error={form.mismatch && repeat !== "" ? tr($locale, "account.mismatch") : undefined}
      bind:value={repeat}
    />
    {#if form.mismatch && repeat === ""}
      <p class="text-xs account-current">{tr($locale, "account.mismatch")}</p>
    {/if}
    {#if errorKey}
      <Banner tone="danger" role="alert">{tr($locale, errorKey)}</Banner>
    {/if}
    {#if saved}
      <Banner tone="success" role="status">{tr($locale, "account.saved")}</Banner>
    {/if}
    <div class="account-actions">
      <Button type="submit" disabled={!form.canSave} loading={saving}>{tr($locale, "account.save")}</Button>
    </div>
  </form>
</Card>

<style>
  .account {
    display: grid;
    gap: 0.75rem;
  }

  .account-title {
    color: var(--text-primary);
  }

  .account-current {
    color: var(--text-secondary);
  }

  .account-actions {
    display: flex;
    justify-content: flex-end;
  }
</style>
