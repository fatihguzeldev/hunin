declare function observe(kind: string, name: string, value?: unknown, unit?: string, operation?: string,
  details?: {
    fields?: Record<string, { unit?: string, meaning?: string }>;
    links?: Array<{ type: string, from: unknown, to: unknown }>;
    task?: string;
  }): void;
