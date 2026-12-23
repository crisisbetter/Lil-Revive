import { useCallback, useEffect, useId, useRef, useState, type KeyboardEvent } from "react";
import { api, on, type AppState, type ConsoleEvent, type Done, type Game, type Kind, type Op, type Question } from "./api";
import { HistorySheet, SettingsSheet } from "./Sheets";

const LABEL: Record<Kind, string> = {
  operation: "Checking", discovery: "Found", finding: "Problem", hypothesis: "Suspect", decision: "Decision",
  modify: "Change", backup: "Backup", test: "Test", failure: "Failed", success: "Passed", info: "Note", ai: "AI", report: "Result",
};

const STATUS: Record<Op, string> = { scan: "Looking for games", troubleshoot: "Troubleshooting", fix: "Repairing", undo: "Undoing changes" };

type Line = ConsoleEvent & { key: number };
let nextKey = 0;
const line = (kind: Kind, text: string, detail: string | null = null): Line => ({ at: new Date().toISOString(), kind, text, detail, key: nextKey++ });

export function App() {
  const [state, setState] = useState<AppState | null>(null);
  const [query, setQuery] = useState("");
  const [lines, setLines] = useState<Line[]>([]);
  const [question, setQuestion] = useState<Question | null>(null);
  const [op, setOp] = useState<Op | null>(null);
  const [stopping, setStopping] = useState(false);
  const [sheet, setSheet] = useState<"settings" | "history" | null>(null);
  const [needGame, setNeedGame] = useState(false);
  const input = useRef<HTMLInputElement>(null);

  const add = useCallback((l: Line) => setLines((v) => [...v.slice(-1999), l]), []);
  const refresh = useCallback(async () => {
    const s = await api.state();
    setState(s);
    return s;
  }, []);

  useEffect(() => {
    refresh().then((s) => setOp(s.running)).catch((e) => add(line("failure", String(e))));
    const off = [
      on<ConsoleEvent>("console", (e) => add({ ...e, key: nextKey++ })),
      on<Question>("question", setQuestion),
      on<string>("question-closed", (id) => setQuestion((q) => (q?.id === id ? null : q))),
      on<Done>("done", (d) => {
        setOp(null);
        setStopping(false);
        setQuestion(null);
        if (d.cancelled) add(line("report", "Stopped"));
        else if (d.error) add(line("failure", d.error));
        void refresh();
      }),
      on("closing", () => {
        setStopping(true);
        add(line("info", "Closing after the current changes are undone"));
      }),
    ];
    return () => off.forEach((f) => f());
  }, [add, refresh]);

  const run = useCallback(async (next: Op, call: () => Promise<void>) => {
    setOp(next);
    try {
      await call();
    } catch (e) {
      setOp(null);
      add(line("failure", String(e)));
    }
  }, [add]);

  const begin = (next: "troubleshoot" | "fix") => {
    const q = query.trim();
    if (!q) {
      setNeedGame(true);
      input.current?.focus();
      return;
    }
    void run(next, () => (next === "fix" ? api.fix(q) : api.troubleshoot(q)));
  };
  const stop = () => {
    setStopping(true);
    void api.cancel();
  };

  return (
    <div className="app">
      <header>
        <h1>REVIVE</h1>
        <nav>
          <button className="quiet" onClick={() => setSheet("history")}>History</button>
          <button className="quiet" onClick={() => setSheet("settings")}>Settings</button>
        </nav>
      </header>

      <div className="controls">
        <GameInput ref_={input} games={state?.games ?? []} value={query} disabled={op !== null} missing={needGame}
          onChange={(v) => { setQuery(v); setNeedGame(false); }} onSubmit={() => begin("troubleshoot")} />
        <button className="main" disabled={op !== null} onClick={() => begin("troubleshoot")}>TROUBLESHOOT</button>
        {op ? (
          <button className="main cancel" disabled={stopping} onClick={stop}>{stopping ? "STOPPING" : "CANCEL"}</button>
        ) : (
          <button className="main fix" onClick={() => begin("fix")}>FIX</button>
        )}
      </div>

      {state?.interrupted.filter(() => !op).slice(0, 1).map((s) => (
        <div className="notice" key={s.id} role="alert">
          <p>A repair of {s.game} was cut off on {new Date(s.started).toLocaleString()}. Undo it to put every file back.</p>
          <button onClick={() => void run("undo", () => api.undo(s.id))}>Undo that repair</button>
        </div>
      ))}

      <Console lines={lines} empty={<Welcome state={state} onScan={() => void run("scan", api.scan)} onPick={(g) => { setQuery(g.name); input.current?.focus(); }} busy={op !== null} />} />

      {question && <Ask key={question.id} q={question} onAnswer={(i) => { void api.answer(question.id, i); setQuestion(null); }} />}
      <Status op={op} waiting={question !== null} stopping={stopping} />

      {sheet === "settings" && state && <SettingsSheet state={state} busy={op !== null} onClose={() => setSheet(null)} onChanged={refresh} onScan={() => { setSheet(null); void run("scan", api.scan); }} />}
      {sheet === "history" && <HistorySheet busy={op !== null} onClose={() => setSheet(null)} onUndo={(id) => { setSheet(null); void run("undo", () => api.undo(id)); }} />}
    </div>
  );
}

function Welcome({ state, onScan, onPick, busy }: { state: AppState | null; onScan: () => void; onPick: (g: Game) => void; busy: boolean }) {
  if (!state) return null;
  return (
    <div className="welcome">
      <h2>Which game is misbehaving?</h2>
      <p>Type its name above, and what goes wrong if you know: <em>Sims 3 crashes on startup</em>.</p>
      <dl>
        <dt>TROUBLESHOOT</dt><dd>Looks for the cause. It changes nothing.</dd>
        <dt>FIX</dt><dd>Repairs, starts the game to test, and undoes what did not help.</dd>
      </dl>
      {state.games.length > 0 ? (
        <>
          <h3>Installed games</h3>
          <ul className="games">
            {state.games.slice(0, 24).map((g) => <li key={g.id}><button disabled={busy} title={g.dir} onClick={() => onPick(g)}>{g.name}</button></li>)}
          </ul>
        </>
      ) : (
        <button disabled={busy} onClick={onScan}>Find my games</button>
      )}
    </div>
  );
}

function GameInput({ games, value, disabled, missing, onChange, onSubmit, ref_ }: {
  games: Game[]; value: string; disabled: boolean; missing: boolean; onChange: (v: string) => void; onSubmit: () => void; ref_: React.RefObject<HTMLInputElement | null>;
}) {
  const id = useId();
  const [open, setOpen] = useState(false);
  const [at, setAt] = useState(-1);
  const q = value.trim().toLowerCase();
  const hits = open ? games.filter((g) => g.name.toLowerCase().includes(q) && g.name.toLowerCase() !== q).slice(0, 8) : [];
  const pick = (g: Game) => {
    onChange(g.name);
    setOpen(false);
    setAt(-1);
  };
  const key = (e: KeyboardEvent) => {
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      setOpen(true);
      if (hits.length) setAt((i) => (i + (e.key === "ArrowDown" ? 1 : hits.length + (i < 0 ? 0 : -1))) % hits.length);
    } else if (e.key === "Escape") {
      setOpen(false);
    } else if (e.key === "Enter") {
      const g = hits[at];
      if (g) pick(g);
      else {
        setOpen(false);
        onSubmit();
      }
    }
  };
  return (
    <div className="field">
      <input ref={ref_} value={value} disabled={disabled} autoFocus spellCheck={false} autoComplete="off" placeholder="Game, and what goes wrong"
        aria-label="Game and problem" role="combobox" aria-expanded={hits.length > 0} aria-controls={id} aria-activedescendant={hits[at] ? `${id}-${at}` : undefined} aria-invalid={missing}
        onChange={(e) => { onChange(e.target.value); setOpen(true); setAt(-1); }} onFocus={() => setOpen(value !== "")} onBlur={() => setOpen(false)} onKeyDown={key} />
      {missing && <p className="hint">Type the name of a game first.</p>}
      {hits.length > 0 && (
        <ul className="suggest" id={id} role="listbox">
          {hits.map((g, i) => (
            <li key={g.id} id={`${id}-${i}`} role="option" aria-selected={i === at} onMouseDown={(e) => { e.preventDefault(); pick(g); }}>
              <span>{g.name}</span><small>{g.dir}</small>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

function Console({ lines, empty }: { lines: Line[]; empty: React.ReactNode }) {
  const box = useRef<HTMLDivElement>(null);
  const [follow, setFollow] = useState(true);
  const last = useRef(0);
  useEffect(() => {
    const b = box.current;
    if (!b || !follow) return;
    const down = () => { b.scrollTop = b.scrollHeight; };
    down();
    // A question below the console makes it smaller; stay at the end then too.
    const r = new ResizeObserver(down);
    r.observe(b);
    return () => r.disconnect();
  }, [lines, follow]);
  // Only the owner scrolls up, so only that stops following.
  const scrolled = (b: HTMLDivElement) => {
    if (b.scrollHeight - b.scrollTop - b.clientHeight < 40) setFollow(true);
    else if (b.scrollTop < last.current - 2) setFollow(false);
    last.current = b.scrollTop;
  };
  return (
    <div className="console-wrap">
      <div className="console" ref={box} role="log" aria-label="Diagnostic console" tabIndex={0}
        onScroll={(e) => scrolled(e.currentTarget)}>
        {lines.length === 0 ? empty : (
          <ol>
            {lines.map((l) => (
              <li key={l.key} className={`k-${l.kind}`}>
                <span className="label">{LABEL[l.kind]}</span>
                <div>
                  {l.detail ? <details><summary>{l.text}</summary><pre>{l.detail}</pre></details> : <p>{l.text}</p>}
                </div>
                <time dateTime={l.at}>{new Date(l.at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" })}</time>
              </li>
            ))}
          </ol>
        )}
      </div>
      {!follow && lines.length > 0 && <button className="latest" onClick={() => setFollow(true)}>Go to latest</button>}
    </div>
  );
}

function Ask({ q, onAnswer }: { q: Question; onAnswer: (i: number) => void }) {
  const first = useRef<HTMLHeadingElement>(null);
  // Focus the question, not a button, so a stray Enter cannot approve anything.
  useEffect(() => first.current?.focus(), []);
  return (
    <section className="ask" aria-labelledby="ask-title">
      <h2 id="ask-title" tabIndex={-1} ref={first}>{q.text}</h2>
      {q.detail && <pre>{q.detail}</pre>}
      <div className={q.options.length > 3 ? "options many" : "options"}>
        {q.options.map((o, i) => <button key={i} className={i === 0 && q.kind !== "choice" ? "yes" : ""} onClick={() => onAnswer(i)}>{o}</button>)}
      </div>
    </section>
  );
}

function Status({ op, waiting, stopping }: { op: Op | null; waiting: boolean; stopping: boolean }) {
  const [secs, setSecs] = useState(0);
  useEffect(() => {
    if (!op) return;
    const t0 = Date.now();
    setSecs(0);
    const t = setInterval(() => setSecs(Math.floor((Date.now() - t0) / 1000)), 1000);
    return () => clearInterval(t);
  }, [op]);
  const text = !op ? "Ready" : stopping ? "Stopping and undoing" : waiting ? "Waiting for your answer" : STATUS[op];
  return (
    <footer className={op ? (waiting ? "waiting" : "busy") : ""}>
      <span role="status">{text}</span>
      {op && <span className="clock">{Math.floor(secs / 60)}:{String(secs % 60).padStart(2, "0")}</span>}
    </footer>
  );
}
