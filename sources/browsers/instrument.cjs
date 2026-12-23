'use strict';

// Runs in the coordinator. The parser is an explicitly trusted, hash-bound
// standalone Acorn distribution. Nothing is loaded from the target directory.
const fs = require('node:fs');
const crypto = require('node:crypto');
const path = require('node:path');
const acorn = require('./acorn.cjs');
const hash = bytes => crypto.createHash('sha256').update(bytes).digest('hex');

function hook(script) {
    const slot = globalThis.Symbol.for('hunin.browser.context');
    const context = globalThis[slot] ??= globalThis.crypto.randomUUID();
    const context_kind = typeof globalThis.document === 'undefined'
        ? 'worker' : globalThis.top === globalThis ? 'page' : 'frame';
    let sequence = 0;
    return index => {
        if (sequence > 1024) return;
        const row = {context, context_kind, script, function:index, sequence:++sequence,
            source_ms:globalThis.performance.now(), origin_ms:globalThis.performance.timeOrigin,
            dropped: sequence > 1024 ? 1 : 0};
        const xhr = new globalThis.XMLHttpRequest();
        xhr.open('POST','./calls',false);
        xhr.setRequestHeader('Content-Type','application/json');
        xhr.send(globalThis.JSON.stringify(row));
        if (xhr.status !== 204) throw new globalThis.Error('function event rejected');
    };
}

// Insert at body entry after directives, leaving return, throw, this, await,
// generator suspension and proper tail position untouched.
function transform(route) {
    if (!acorn.version.startsWith('8.')) throw Error('Acorn 8 required');
    const input = fs.readFileSync(path.join(__dirname, route), 'utf8');
    const options = {ecmaVersion:'latest', sourceType:'script', locations:true};
    const program = acorn.parse(input, options);
    const functions = [];
    const binding = '__hunin_' + hash(input).slice(0,24);
    const afterDirectives = (node, index) => {
        for (const stmt of node.body) {
            if (!stmt.directive) break;
            index = stmt.end;
        }
        return index;
    };
    const start = afterDirectives(program, 0);
    const edits = [[start, ';const ' + binding + '=(' + hook.toString() + ')(' + JSON.stringify(route) + ');']];
    function visit(node, parent) {
        if (!node || typeof node !== 'object' || !node.type) return;
        if (node.type === 'WithStatement' || node.type === 'CallExpression' && node.callee.name === 'eval'
            || node.type === 'Identifier' && [binding,'globalThis'].includes(node.name))
            throw Error('unsupported dynamic or shadowed instrumentation binding');
        if (['FunctionExpression','FunctionDeclaration','ArrowFunctionExpression'].includes(node.type)) {
            if (node.body.type !== 'BlockStatement') throw Error('function requires a block body');
            if (functions.length >= 4096) throw Error('too many script functions');
            const id = functions.length;
            const name = node.id?.name || parent.id?.name || parent.key?.name || '(anonymous)';
            if (name.length > 512) throw Error('function name too long');
            functions.push({id, name, lineNumber:node.loc.start.line-1,
                columnNumber:node.loc.start.column, async:node.async, generator:node.generator});
            edits.push([afterDirectives(node.body, node.body.start+1), ';' + binding + '(' + id + ');']);
        }
        for (const child of Object.values(node)) {
            if (Array.isArray(child)) {
                for (const item of child) visit(item,node);
            } else visit(child,node);
        }
    }
    visit(program);
    let previous = 0;
    const pieces = [];
    for (const [index, text] of edits.sort((a,b) => a[0]-b[0])) {
        pieces.push(input.slice(previous,index), text);
        previous = index;
    }
    const output = pieces.join('') + input.slice(previous);
    acorn.parse(output, options);
    const target = path.join(__dirname, 'observed-' + route);
    const manifest = {functions, input:hash(input), output:hash(output), parser:acorn.version};
    fs.writeFileSync(target,output,{flag:'wx'});
    fs.writeFileSync(target.replace(/\.js$/, '.json'),JSON.stringify(manifest),{flag:'wx'});
    return manifest;
}
module.exports = transform;
