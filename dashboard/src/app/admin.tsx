import { useEffect, useState, type FormEvent } from "react";
import { RiLockLine, RiLogoutBoxRLine } from "@remixicon/react";
import { getJSON, postJSON, type AdminStatus, type Settings, type SettingsInfo } from "./api";
import { Button, Field, Input, Notice, Select } from "./form";
import { Card } from "./panels";

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** "Log in" goes to the Admin section, "Log out" ends the login. */
export function LoginButton({ admin, onChange }: { admin: boolean; onChange: () => void }) {
  const logout = async () => {
    await postJSON("api/logout", {}).catch(() => {});
    onChange();
  };
  const login = () => {
    document.getElementById("admin")?.scrollIntoView();
    document.getElementById("admin-password")?.focus({ preventScroll: true });
  };
  return (
    <Button className="h-9 border-0 bg-background-secondary-default px-3" onClick={admin ? logout : login}>
      {admin ? <RiLogoutBoxRLine className="size-4" aria-hidden /> : <RiLockLine className="size-4" aria-hidden />}
      {admin ? "Log out" : "Log in"}
    </Button>
  );
}

export function AdminPanel({ status, onLogin, onSaved }: { status: AdminStatus | null; onLogin: () => void; onSaved: () => void }) {
  if (!status) return <Card className="h-40">{null}</Card>;
  if (status.logged_in) return <SettingsForm onSaved={onSaved} onExpired={onLogin} />;
  if (status.password_set) return <PasswordForm onLogin={onLogin} />;
  if (status.can_set_password) return <PasswordForm create onLogin={onLogin} />;
  return (
    <Card title="No admin password yet">
      <p className="px-4 pb-4 text-body-regular text-text-secondary">
        Set it on the cache machine itself: open this page there, or run <code>lancache set-password</code> as administrator or with sudo.
      </p>
    </Card>
  );
}

function PasswordForm({ create = false, onLogin }: { create?: boolean; onLogin: () => void }) {
  const [password, setPassword] = useState("");
  const [again, setAgain] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (create && password !== again) {
      setError("The two passwords are not the same.");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await postJSON(create ? "api/password" : "api/login", { password });
      onLogin();
    } catch (err) {
      setError(message(err));
    } finally {
      setBusy(false);
    }
  };
  const complete = create ? "new-password" : "current-password";
  return (
    <Card
      title={create ? "Set an admin password" : "Log in"}
      note={
        create
          ? "It protects the settings, and which PC downloaded what. This is only possible on the cache machine."
          : "To see which PC downloaded what, and to change settings."
      }
    >
      <form onSubmit={submit} className="flex max-w-sm flex-col gap-4 px-4 pb-4">
        <input type="text" name="username" autoComplete="username" value="admin" readOnly hidden />
        <Field id="admin-password" label="Password" help={create ? "At least 8 characters." : undefined}>
          <Input id="admin-password" type="password" autoComplete={complete} required value={password} onChange={(e) => setPassword(e.target.value)} />
        </Field>
        {create && (
          <Field id="admin-password-again" label="Password again">
            <Input id="admin-password-again" type="password" autoComplete={complete} required value={again} onChange={(e) => setAgain(e.target.value)} />
          </Field>
        )}
        {error && <Notice tone="error">{error}</Notice>}
        <Button type="submit" primary disabled={busy}>
          {create ? "Set password" : "Log in"}
        </Button>
      </form>
    </Card>
  );
}

const EVERY = "0.0.0.0";
const dnsList = (text: string) => text.split(/[\s,;]+/).filter(Boolean);

function SettingsForm({ onSaved, onExpired }: { onSaved: () => void; onExpired: () => void }) {
  const [info, setInfo] = useState<SettingsInfo | null>(null);
  const [form, setForm] = useState({ cache_dir: "", dns: "", cache_ip: "", listen_ip: "" });
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState<string[] | null>(null);
  const [busy, setBusy] = useState(false);

  const load = async () => {
    const next = await getJSON<SettingsInfo>("api/settings");
    const c = next.current;
    setInfo(next);
    setForm({ cache_dir: c.cache_dir, dns: c.upstream_dns.join(", "), cache_ip: c.cache_ip, listen_ip: c.listen_ip ?? "" });
  };
  useEffect(() => {
    // Refused only when the login has ended.
    load().catch(onExpired);
  }, []);
  if (!info) return <Card className="h-80">{null}</Card>;

  const { current, file, local_ips } = info;
  const set = (key: keyof typeof form) => (value: string) => {
    setDone(null);
    setForm((f) => ({ ...f, [key]: value }));
  };
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError(null);
    setDone(null);
    try {
      const { warnings } = await postJSON<{ warnings: string[] }>("api/settings", {
        cache_dir: form.cache_dir,
        upstream_dns: dnsList(form.dns),
        cache_ip: form.cache_ip,
        listen_ip: form.listen_ip,
      });
      await load();
      setDone(warnings);
      onSaved();
    } catch (err) {
      setError(message(err));
    } finally {
      setBusy(false);
    }
  };

  const unsaved =
    form.cache_dir.trim() !== current.cache_dir ||
    dnsList(form.dns).join() !== current.upstream_dns.join() ||
    form.cache_ip !== current.cache_ip ||
    form.listen_ip !== (current.listen_ip ?? "");
  const names: [keyof Settings, string][] = [
    ["cache_dir", "cache folder"],
    ["upstream_dns", "upstream DNS"],
    ["cache_ip", "cache IP"],
    ["listen_ip", "listening address"],
  ];
  const changed = names.filter(([k]) => String(current[k] ?? "") !== String(file[k] ?? "")).map(([, name]) => name);
  const ips = [...new Set([current.cache_ip, ...local_ips])];
  const listen = [...new Set(["", EVERY, current.listen_ip ?? ""])];

  return (
    <Card title="Settings" note="Changes apply right away. Downloads in progress are not cut off.">
      <form onSubmit={submit} className="flex flex-col gap-5 px-4 pb-4">
        <div className="grid items-start gap-5 md:grid-cols-2">
          <Field
            id="set-dir"
            label="Cache folder"
            help={
              form.cache_dir.trim() !== current.cache_dir
                ? `Games already in ${current.cache_dir} stay there and are not moved. The new folder starts with what is in it.`
                : "Where downloaded games are stored, as a full path."
            }
          >
            <Input id="set-dir" aria-describedby="set-dir-help" required spellCheck={false} value={form.cache_dir} onChange={(e) => set("cache_dir")(e.target.value)} />
          </Field>
          <Field id="set-dns" label="Upstream DNS servers" help="Real DNS servers for everything that is not cached. Separate them with commas.">
            <Input id="set-dns" aria-describedby="set-dns-help" required spellCheck={false} value={form.dns} onChange={(e) => set("dns")(e.target.value)} />
          </Field>
          <Field
            id="set-ip"
            label="Cache IP address"
            help={
              form.cache_ip !== current.cache_ip
                ? `Also change the DNS server in your router from ${current.cache_ip} to ${form.cache_ip}, then reconnect the PCs.`
                : "This machine's address on the network. PCs are sent here for game downloads."
            }
          >
            <Select id="set-ip" aria-describedby="set-ip-help" className="h-10 bg-background-primary-default" value={form.cache_ip} onChange={set("cache_ip")}>
              {ips.map((ip) => (
                <option key={ip} value={ip}>
                  {ip}
                </option>
              ))}
            </Select>
          </Field>
          <Field id="set-listen" label="Listen on" help="Which address of this machine answers DNS, HTTP and HTTPS.">
            <Select id="set-listen" aria-describedby="set-listen-help" className="h-10 bg-background-primary-default" value={form.listen_ip} onChange={set("listen_ip")}>
              {listen.map((ip) => (
                <option key={ip} value={ip}>
                  {ip === "" ? "Only the cache IP address" : ip === EVERY ? "Every address (0.0.0.0)" : ip}
                </option>
              ))}
            </Select>
          </Field>
        </div>
        {error && <Notice tone="error">{error}</Notice>}
        {done && <Notice tone="ok">Saved and in use.</Notice>}
        {done?.map((w) => (
          <Notice key={w} tone="warning">
            {w}
          </Notice>
        ))}
        <div className="flex flex-wrap items-center gap-x-4 gap-y-2">
          <Button type="submit" primary disabled={busy || !unsaved}>
            {busy ? "Applying" : "Save"}
          </Button>
          {changed.length > 0 && (
            <p className="text-body-2-regular text-text-secondary">Set here instead of in lancache.toml: {changed.join(", ")}.</p>
          )}
        </div>
      </form>
    </Card>
  );
}
