import { useEffect, useRef, useState, type ReactNode } from "react";
import { api, type AppState, type CaseSummary, type Session } from "./api";

function Sheet({ title, onClose, children }: { title: string; onClose: () => void; children: ReactNode }) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const d = ref.current;
    if (d && !d.open) d.showModal();
  }, []);
  return (
    <dialog ref={ref} className="sheet" aria-label={title} onClose={onClose} onClick={(e) => { if (e.target === ref.current) onClose(); }}>
      <div className="sheet-body">
        <div className="sheet-head"><h2>{title}</h2><button className="quiet" onClick={onClose}>Close</button></div>
        {children}
      </div>
    </dialog>
  );
}

export function SettingsSheet({ state, busy, onClose, onChanged, onScan }: { state: AppState; busy: boolean; onClose: () => void; onChanged: () => Promise<unknown>; onScan: () => void }) {
  const [key, setKey] = useState("");
  const [model, setModel] = useState(state.ai_model);
  const [extra, setExtra] = useState(state.extra);
  const [exclude, setExclude] = useState(state.exclude);
  const [msg, setMsg] = useState<string | null>(null);
  const save = async (done: string, ...calls: (() => Promise<void>)[]) => {
    try {
      for (const c of calls) await c();
      await onChanged();
      setMsg(done);
    } catch (e) {
      setMsg(String(e));
    }
  };
  return (
    <Sheet title="Settings" onClose={onClose}>
      <section>
        <h3>AI analysis</h3>
        <p>REVIVE diagnoses and repairs without AI. With an Anthropic API key, Claude also reviews the evidence and can suggest repairs. You see what is sent before anything leaves this computer.</p>
        {state.ai_key ? (
          <div className="row"><span>A key is stored in Windows Credential Manager.</span><button onClick={() => void save("Key removed", () => api.setAiKey(""))}>Remove key</button></div>
        ) : (
          <form onSubmit={(e) => { e.preventDefault(); void save("Key saved", () => api.setAiKey(key)).then(() => setKey("")); }}>
            <label>Anthropic API key<input type="password" autoComplete="off" value={key} onChange={(e) => setKey(e.target.value)} /></label>
            <button disabled={!key.trim()}>Save key</button>
          </form>
        )}
        <form onSubmit={(e) => { e.preventDefault(); void save("Model saved", () => api.set("ai.model", model.trim())); }}>
          <label>Model<input value={model} placeholder="claude-opus-5-6" spellCheck={false} onChange={(e) => setModel(e.target.value)} /></label>
          <button disabled={model.trim() === state.ai_model}>Save model</button>
        </form>
        {state.ai_always && <div className="row"><span>Evidence is sent without asking each time.</span><button onClick={() => void save("REVIVE will ask before sending", () => api.set("consent.ai", ""))}>Ask me again</button></div>}
      </section>
      <section>
        <h3>Where to look for games</h3>
        <form onSubmit={(e) => { e.preventDefault(); void save("Folders saved", () => api.set("scan.extra", extra), () => api.set("scan.exclude", exclude)); }}>
          <label>Also look in, one folder per line<textarea rows={3} spellCheck={false} placeholder="D:\Games" value={extra} onChange={(e) => setExtra(e.target.value)} /></label>
          <label>Never look in<textarea rows={2} spellCheck={false} value={exclude} onChange={(e) => setExclude(e.target.value)} /></label>
          <button disabled={extra === state.extra && exclude === state.exclude}>Save folders</button>
        </form>
        <div className="row"><button disabled={busy} onClick={onScan}>Find games now</button>
          {state.scan_allowed && <button disabled={busy} onClick={() => void save("REVIVE will ask before the next scan", () => api.set("consent.scan", ""))}>Withdraw scan permission</button>}
        </div>
      </section>
      <p className="msg" role="status">{msg}</p>
      <p className="version">REVIVE {state.version}</p>
    </Sheet>
  );
}

const OUTCOME: Record<string, string> = {
  resolved: "Resolved", improved_unverified: "Repaired, not confirmed", nothing_wrong_found: "Nothing wrong found",
  needs_owner: "Needs you", unresolved: "Not resolved", cancelled: "Cancelled",
};
const SESSION: Record<Session["status"], string> = { active: "In progress", committed: "In place", rolled_back: "Undone" };

export function HistorySheet({ busy, onClose, onUndo }: { busy: boolean; onClose: () => void; onUndo: (id: string) => void }) {
  const [data, setData] = useState<{ cases: CaseSummary[]; sessions: Session[] } | null>(null);
  const [report, setReport] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => { api.history().then(setData, (e) => setError(String(e))); }, []);
  if (report !== null) {
    return (
      <Sheet title="Report" onClose={onClose}>
        <div className="row"><button onClick={() => setReport(null)}>Back to history</button><button onClick={() => void navigator.clipboard.writeText(report)}>Copy report</button></div>
        <pre className="report">{report}</pre>
      </Sheet>
    );
  }
  const when = (s: string) => new Date(s).toLocaleString([], { dateStyle: "medium", timeStyle: "short" });
  return (
    <Sheet title="History" onClose={onClose}>
      {error && <p className="msg">{error}</p>}
      <section>
        <h3>Repairs</h3>
        {data?.sessions.length === 0 && <p>No repairs yet. Each one will be listed here and can be undone.</p>}
        <ul className="list">
          {data?.sessions.map((s) => (
            <li key={s.id}><div><strong>{s.game}</strong><small>{when(s.started)}, {s.interrupted ? "Cut off" : SESSION[s.status]}</small></div>
              {s.undoable && (s.status === "committed" || s.interrupted) && <button disabled={busy} onClick={() => onUndo(s.id)}>Undo</button>}</li>
          ))}
        </ul>
      </section>
      <section>
        <h3>Diagnoses</h3>
        {data?.cases.length === 0 && <p>No diagnoses yet.</p>}
        <ul className="list">
          {data?.cases.map((c) => (
            <li key={c.id}><div><strong>{c.game}</strong><small>{when(c.created)}, {c.outcome ? OUTCOME[c.outcome] ?? c.outcome : "Diagnosed"}</small></div>
              <button onClick={() => api.report(c.id).then(setReport, (e) => setError(String(e)))}>Open report</button></li>
          ))}
        </ul>
      </section>
    </Sheet>
  );
}
