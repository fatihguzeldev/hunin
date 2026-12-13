export interface Hunin {
  measure(name: string, value: number, unit?: string): void
  mark(name: string): void
  counter(name: string, delta?: number): void
  span(name: string): () => void
}
export declare function createRecorder(now?: () => number): {
  hunin: Hunin
  finish(output?: unknown): {
    version: 1
    duration_ns: number
    dropped: number
    events: [string, string, number, string][]
    output: unknown
  }
}
