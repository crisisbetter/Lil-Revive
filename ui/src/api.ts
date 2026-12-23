import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export type Kind =
  | "operation" | "discovery" | "finding" | "hypothesis" | "decision" | "modify" | "backup"
  | "test" | "failure" | "success" | "info" | "ai" | "report";

export interface ConsoleEvent { at: string; kind: Kind; text: string; detail: string | null }
export interface Question { id: string; kind: "consent" | "approval" | "choice" | "user_test"; text: string; detail: string | null; options: string[] }
export interface Game { id: string; name: string; store: string; dir: string }
export interface Session { id: string; game: string; started: string; status: "active" | "committed" | "rolled_back"; interrupted: boolean; undoable: boolean }
export interface CaseSummary { id: string; game: string; created: string; outcome: string | null }
export type Op = "scan" | "troubleshoot" | "fix" | "undo";
export interface Done { op: Op; error: string | null; cancelled: boolean; case: { id: string; game: string; outcome: string | null; level: string } | null }
export interface AppState {
  version: string; games: Game[]; scan_allowed: boolean; ai_key: boolean; ai_model: string; ai_always: boolean;
  extra: string; exclude: string; running: Op | null; interrupted: Session[];
}

export const api = {
  state: () => invoke<AppState>("state"),
  scan: () => invoke<void>("scan"),
  troubleshoot: (query: string) => invoke<void>("troubleshoot", { query }),
  fix: (query: string) => invoke<void>("fix", { query }),
  undo: (session: string) => invoke<void>("undo", { session }),
  cancel: () => invoke<void>("cancel"),
  answer: (id: string, choice: number | null) => invoke<void>("answer", { id, choice }),
  setAiKey: (key: string) => invoke<void>("set_ai_key", { key }),
  set: (key: string, value: string) => invoke<void>("set_setting", { key, value }),
  history: () => invoke<{ cases: CaseSummary[]; sessions: Session[] }>("history"),
  report: (id: string) => invoke<string>("report", { case: id }),
};

/** Subscribes to an event for the lifetime of an effect. */
export function on<T>(name: string, f: (payload: T) => void): () => void {
  const un = listen<T>(name, (e) => f(e.payload));
  return () => void un.then((u) => u());
}
