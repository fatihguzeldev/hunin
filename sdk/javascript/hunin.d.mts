type Endpoint = string | number | Record<string, unknown>;
type Description = { unit: string; meaning?: string } | { meaning: string; unit?: string };
type Details = {
  fields?: Record<`value.${string}`, Description>;
  links?: Array<{ type: string; from: Endpoint; to: Endpoint; authority?: string }>;
};

export function observe(kind: 'start' | 'end', name: string, value: unknown,
  unit: string, operation: string, details?: Details): void;
export function observe(kind: 'increment' | 'total' | 'gauge' | 'value' | 'metric',
  name: string, value: number, unit: string, operation?: string, details?: Details): void;
export function observe(kind: 'custom', name: string, value: Record<string, unknown>,
  unit?: string, operation?: string, details?: Details): void;
export function observe(kind: 'event' | 'mark' | 'check' | 'sample', name: string,
  value?: unknown, unit?: string, operation?: string, details?: Details): void;
export function handoff(): string;
export function runTask<T>(name: string, callback: () => T, transfer?: string): T;
