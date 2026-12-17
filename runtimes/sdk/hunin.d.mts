export type Data = null | boolean | number | string | readonly Data[] | { readonly [key: string]: Data }
export interface Hunin {
  record(name: string, payload: { readonly [key: string]: Data }): boolean
  complete(name: string): boolean
  measure(name: string, value: number, unit?: string): void
  mark(name: string): void
  counter(name: string, delta?: number): void
  span(name: string): () => void
}
export declare function createRecorder(now?: () => number, declarations?: string): {
  hunin: Hunin
  finish(output?: unknown): {
    version: 1
    duration_ns: number
    dropped: number
    events: [string, string, number, string][]
    output: unknown
    custom?: null | { rows: [string, Data][], status: Record<string, { retained: number, dropped: number, complete: boolean }> }
  }
}
