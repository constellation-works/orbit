// Node ships Acorn for its own module parsing. Fail closed if it changes or is absent.
const acorn = require('internal/deps/acorn/acorn/dist/acorn');
const fs = require('node:fs');

const globals = new Set([
  'Array', 'ArrayBuffer', 'BigInt', 'Boolean', 'Date', 'Error', 'Infinity',
  'Intl', 'JSON', 'Map', 'Math', 'NaN', 'Number', 'Object', 'Promise',
  'RegExp', 'Set', 'String', 'Symbol', 'TypeError', 'Uint8Array', 'URL',
  'URLSearchParams', 'WeakMap', 'WeakSet', 'AbortController', 'Blob',
  'CustomEvent', 'DOMParser', 'Event', 'EventSource', 'FormData', 'Headers',
  'IntersectionObserver', 'MutationObserver', 'Notification', 'ResizeObserver',
  'TextDecoder', 'WebSocket', 'XMLHttpRequest', 'cancelAnimationFrame',
  'clearInterval', 'clearTimeout', 'console', 'crypto', 'document', 'fetch',
  'globalThis', 'history', 'localStorage', 'location', 'navigator',
  'CSS', 'HashChangeEvent', 'MouseEvent', 'Node', 'NodeFilter', 'Proxy', 'Response',
  'decodeURIComponent', 'encodeURIComponent', 'getComputedStyle', 'isNaN',
  'matchMedia', 'parseFloat', 'parseInt', 'performance', 'queueMicrotask', 'requestAnimationFrame', 'sessionStorage',
  'setInterval', 'setTimeout', 'structuredClone', 'undefined', 'window',
]);

class Scope {
  constructor(parent, functionScope = false) {
    this.parent = parent;
    this.functionScope = functionScope;
    this.names = new Set();
  }
  has(name) { return this.names.has(name) || !!this.parent?.has(name); }
  varScope() { return this.functionScope || !this.parent ? this : this.parent.varScope(); }
}

function check(path) {
  const tree = acorn.parse(fs.readFileSync(path, 'utf8'), {
    ecmaVersion: 'latest', sourceType: 'module', locations: true,
  });
  const root = new Scope(null, true);
  const refs = [];
  function pattern(node, scope) {
    if (!node) return;
    switch (node.type) {
      case 'Identifier': scope.names.add(node.name); break;
      case 'RestElement': pattern(node.argument, scope); break;
      case 'AssignmentPattern': pattern(node.left, scope); visit(node.right, scope); break;
      case 'ArrayPattern': node.elements.forEach(n => pattern(n, scope)); break;
      case 'ObjectPattern':
        for (const p of node.properties) {
          if (p.type === 'RestElement') pattern(p.argument, scope);
          else { if (p.computed) visit(p.key, scope); pattern(p.value, scope); }
        }
        break;
      default: throw new Error(`Unsupported binding pattern: ${node.type}`);
    }
  }
  function visit(node, scope) {
    if (!node) return;
    if (Array.isArray(node)) { node.forEach(n => visit(n, scope)); return; }
    if (typeof node !== 'object' || !node.type) return;
    switch (node.type) {
      case 'Identifier': refs.push([node, scope]); return;
      case 'ImportDeclaration': node.specifiers.forEach(s => pattern(s.local, scope)); return;
      case 'ExportAllDeclaration': return;
      case 'ExportNamedDeclaration':
        if (node.declaration) visit(node.declaration, scope);
        else if (!node.source) node.specifiers.forEach(s => visit(s.local, scope));
        return;
      case 'VariableDeclaration':
        for (const d of node.declarations) {
          pattern(d.id, node.kind === 'var' ? scope.varScope() : scope);
          visit(d.init, scope);
        }
        return;
      case 'FunctionDeclaration': case 'FunctionExpression': case 'ArrowFunctionExpression': {
        if (node.type === 'FunctionDeclaration' && node.id) pattern(node.id, scope);
        const inner = new Scope(scope, true);
        if (node.id) pattern(node.id, inner);
        if (node.type !== 'ArrowFunctionExpression') inner.names.add('arguments');
        node.params.forEach(p => pattern(p, inner));
        visit(node.body, inner); return;
      }
      case 'BlockStatement': case 'StaticBlock': {
        const inner = new Scope(scope, node.type === 'StaticBlock');
        visit(node.body, inner); return;
      }
      case 'ForStatement': case 'ForInStatement': case 'ForOfStatement': {
        const inner = new Scope(scope);
        for (const [key, value] of Object.entries(node)) if (key !== 'type') visit(value, inner);
        return;
      }
      case 'SwitchStatement': {
        visit(node.discriminant, scope);
        const inner = new Scope(scope);
        visit(node.cases, inner);
        return;
      }
      case 'CatchClause': {
        const inner = new Scope(scope); pattern(node.param, inner); visit(node.body, inner); return;
      }
      case 'ClassDeclaration': case 'ClassExpression': {
        if (node.type === 'ClassDeclaration' && node.id) pattern(node.id, scope);
        const inner = new Scope(scope);
        if (node.id) pattern(node.id, inner);
        visit(node.superClass, inner); visit(node.body, inner); return;
      }
      case 'MemberExpression': visit(node.object, scope); if (node.computed) visit(node.property, scope); return;
      case 'Property': case 'MethodDefinition': case 'PropertyDefinition':
        if (node.computed) visit(node.key, scope);
        visit(node.value, scope); return;
      case 'LabeledStatement': visit(node.body, scope); return;
      case 'BreakStatement': case 'ContinueStatement': case 'MetaProperty': case 'PrivateIdentifier': return;
      default:
        for (const [key, value] of Object.entries(node)) if (key !== 'type') visit(value, scope);
    }
  }
  visit(tree, root);
  return refs.filter(([node, scope]) => !globals.has(node.name) && !scope.has(node.name))
    .map(([node]) => `${path}:${node.loc.start.line}: ${node.name}`);
}

let failed = false;
for (const path of process.argv.slice(2)) {
  try {
    const errors = check(path);
    if (errors.length) { console.error(errors.join('\n')); failed = true; }
  } catch (error) {
    console.error(`${path}: ${error.message}`); failed = true;
  }
}
if (failed) process.exitCode = 1;
