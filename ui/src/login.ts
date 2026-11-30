// Log in to Claude: paste a Claude Platform API key, which the daemon checks
// and saves in the user's config folder. The key goes one way only; the
// browser never gets it back. A key from ANTHROPIC_API_KEY cannot be changed
// from here.

import type { AiMsg, Client } from "./protocol.ts";

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;

export class LoginPanel {
  private msg: AiMsg | null = null;
  private busy = false;
  /** Open the AI panel once the daemon reports AI on after a login. */
  private openAfterLogin = false;

  constructor(
    private client: Client,
    private status: (text: string, error?: boolean) => void,
    private onLogin: () => void,
  ) {
    const dialog = $<HTMLDialogElement>("login");
    $("login-open").onclick = () => this.open();
    $("login-cancel").onclick = () => dialog.close();
    $("login-form").onsubmit = (e) => {
      e.preventDefault();
      void this.submit();
    };
    $("ai-logout").onclick = () => void this.logout();
  }

  open() {
    const key = $<HTMLInputElement>("login-key");
    key.value = "";
    this.note("");
    $<HTMLDialogElement>("login").showModal();
    key.focus();
  }

  update(m: AiMsg) {
    this.msg = m;
    $("login-open").hidden = m.available;
    $("ai-logout").hidden = m.login !== "saved";
    if (m.available) $<HTMLDialogElement>("login").close();
    this.maybeOpen();
  }

  private maybeOpen() {
    if (!this.openAfterLogin || !this.msg?.available) return;
    this.openAfterLogin = false;
    this.onLogin();
  }

  private note(text: string, error = false) {
    const el = $("login-status");
    el.textContent = text;
    el.classList.toggle("err", error);
  }

  private async submit() {
    if (this.busy) return;
    const input = $<HTMLInputElement>("login-key");
    const key = input.value.trim();
    if (!key) {
      this.note("Paste an API key first.", true);
      return;
    }
    this.busy = true;
    $<HTMLButtonElement>("login-go").disabled = true;
    this.note("Checking the key...");
    const ack = await this.client.aiLogin(key);
    this.busy = false;
    $<HTMLButtonElement>("login-go").disabled = false;
    if (!ack.ok) {
      this.note(ack.error ?? "login failed", true);
      return;
    }
    input.value = "";
    $<HTMLDialogElement>("login").close();
    this.status("logged in to Claude: AI is on (the AI button or A opens the panel)");
    this.openAfterLogin = true;
    this.maybeOpen();
  }

  private async logout() {
    if (this.msg?.login !== "saved") return;
    if (!confirm("Log out of Claude? The saved API key is deleted from this computer and AI turns off.")) return;
    const ack = await this.client.aiLogout();
    this.status(ack.ok ? "logged out of Claude: AI is off" : (ack.error ?? "logout failed"), !ack.ok);
  }
}
