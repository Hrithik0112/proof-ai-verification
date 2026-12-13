export type Verdict = 'passed' | 'failed' | 'inconclusive' | 'blocked' | 'skipped';
export type Mode = 'pre_implementation' | 'retrospective';
export type Page = 'requirements' | 'plan' | 'run' | 'history' | 'settings';

export interface Project {
  path: string;
  name: string;
  metadata: { frameworks: string[]; package_manager: string | null; npm_scripts: string[] };
}

export interface Criterion {
  id: string;
  statement: string;
  source_text: string;
  required: boolean;
  ambiguity: string | null;
}
export interface Requirements { criteria: Criterion[] }
export interface Draft {
  schema_version: 1;
  requirements: Requirements;
  repository: string;
  mode: Mode;
  checks: { id: string; criterion_ids: string[]; timeout_seconds: number; action: { type: string; script?: string } }[];
  unverified: { criterion_id: string; reason: string }[];
  server?: { script: string; port: number; ready_path: string } | null;
}

export interface Preview { endpoint: string; sha256: string; request: unknown }

export interface Check {
  check_id: string;
  required: boolean;
  verdict: Verdict;
  duration_ms: number;
  reason?: { code: string; message?: string };
  evidence: { type: string; text?: string; truncated?: boolean; observations?: Assertion[] }[];
}

export interface Assertion { label: string; expected: unknown; actual: unknown; matched: boolean }
export interface Coverage { criterion_id: string; required: boolean; verdict: Verdict; check_ids: string[]; reason?: string }

export interface Summary {
  run_id: number;
  project: string;
  kind: string;
  status: string;
  verdict: Verdict;
  started_at_ms: number;
  source_sha256: string | null;
  replayable: boolean;
  evidence_intact: boolean | null;
}

export interface Artifact { kind: string; check_id: string | null; sha256: string; bytes: number; verified: boolean }
export interface Report extends Summary {
  plan_sha256: string | null;
  evidence_intact: boolean;
  evidence: Artifact[];
  result: { checks?: Check[]; criteria?: Coverage[]; stdout?: { text: string }; stderr?: { text: string } } | null;
}

export type Progress =
  | { type: 'preparing' }
  | { type: 'started'; run_id: number }
  | { type: 'check_started'; check_id: string }
  | { type: 'logs'; check_id: string; stdout: string; stderr: string; truncated: boolean }
  | { type: 'check_finished'; check_id: string; verdict: Verdict };

export type Update = { type: 'progress'; event: Progress } | { type: 'finished'; report: { run_id: number } } | { type: 'error'; message: string };
export type RunRequest = { kind: 'demo' } | { kind: 'plan'; draft: Draft; fetch: boolean } | { kind: 'rerun'; run_id: number };
export interface RunLine { id: string; state: Verdict | 'running'; stdout: string; stderr: string; truncated: boolean }

export interface Settings {
  provider_configured: boolean;
  store_directory: string;
  docker: { version?: string; runner_ready: boolean; browser_ready: boolean; error?: string };
}
