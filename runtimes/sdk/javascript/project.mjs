import { createRequire } from 'node:module';
import { resolve } from 'node:path';
import process from 'node:process';
import { pathToFileURL } from 'node:url';

// import from the real file so its own imports use the project's module graph.
const root = process.env.HUNIN_PROJECT;
if (!root) throw new Error('project imports require an execution context');
export function project(file) {
  return import(pathToFileURL(resolve(root, file)).href);
}
export const projectRequire = createRequire(resolve(root, 'package.json'));
