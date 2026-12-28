// List the string values of dashboard JavaScript for check-removed-dashboard-labels.py.
//
// Reads a JSON list of {path, text} on stdin and writes, in the same order, a JSON
// list of [value, role] lists. The role says where the string sits: `class` in a
// class list, `key` as a property name, `text` anywhere else. Comments and regular
// expressions are not strings, and a template literal with substitutions has no fixed
// value, so only the strings inside its substitutions are listed.
//
// Node ships Acorn for its own module parsing. Fail closed if it changes or is absent.
const acorn = require('internal/deps/acorn/acorn/dist/acorn');
const fs = require('node:fs');

// `class`, `className`, `classList`, `cls` and names that end in one, such as `rowClass`.
const CLASS_NAME = /(?:[Cc]lass(?:es|Name|List)?|cls)$/;
// Expressions whose value can be the string inside them.
const PASS_THROUGH = new Set([
  'ConditionalExpression', 'LogicalExpression', 'BinaryExpression', 'TemplateLiteral',
]);

function parse(text) {
  const options = { ecmaVersion: 'latest', locations: true };
  try {
    return acorn.parse(text, { ...options, sourceType: 'module' });
  } catch (error) {
    // A vendored bundle may be a classic script that strict module code refuses.
    try {
      return acorn.parse(text, { ...options, sourceType: 'script' });
    } catch {
      throw error;
    }
  }
}

function nameOf(node) {
  switch (node?.type) {
    case 'Identifier': case 'PrivateIdentifier': return node.name;
    case 'Literal': return String(node.value);
    case 'MemberExpression': return nameOf(node.property);
    default: return '';
  }
}

// The name a node's value is bound to, given its ancestors from the root down.
function sinkName(node, ancestors) {
  let child = node;
  for (let index = ancestors.length - 1; index >= 0; index -= 1) {
    const parent = ancestors[index];
    if (PASS_THROUGH.has(parent.type)
        || (parent.type === 'ArrowFunctionExpression' && parent.body === child)) {
      child = parent;
      continue;
    }
    switch (parent.type) {
      case 'Property': case 'PropertyDefinition':
        return parent.value === child ? nameOf(parent.key) : '';
      case 'VariableDeclarator': return parent.init === child ? nameOf(parent.id) : '';
      case 'AssignmentExpression': case 'AssignmentPattern':
        return parent.right === child ? nameOf(parent.left) : '';
      case 'CallExpression':
        // `node.classList.add("a b")`
        return parent.callee.type === 'MemberExpression' ? nameOf(parent.callee.object) : '';
      default: return '';
    }
  }
  return '';
}

function role(node, ancestors) {
  const parent = ancestors.at(-1);
  if (parent && 'key' in parent && parent.key === node && !parent.computed) return 'key';
  return CLASS_NAME.test(sinkName(node, ancestors)) ? 'class' : 'text';
}

function strings(tree) {
  const found = [];
  const ancestors = [];
  function visit(node) {
    if (Array.isArray(node)) { node.forEach(visit); return; }
    if (!node || typeof node !== 'object' || typeof node.type !== 'string') return;
    if (node.type === 'Literal') {
      if (typeof node.value === 'string') found.push([node.value, role(node, ancestors)]);
      return;
    }
    if (node.type === 'TemplateLiteral' && node.expressions.length === 0) {
      // An invalid escape in a tagged template has no cooked value.
      const value = node.quasis[0].value.cooked;
      if (value != null) found.push([value, role(node, ancestors)]);
      return;
    }
    ancestors.push(node);
    Object.values(node).forEach(visit);
    ancestors.pop();
  }
  visit(tree);
  return found;
}

const results = [];
for (const { path, text } of JSON.parse(fs.readFileSync(0, 'utf8'))) {
  try {
    results.push(strings(parse(text)));
  } catch (error) {
    console.error(`${path}: cannot parse JavaScript: ${error.message}`);
    process.exitCode = 1;
  }
}
if (!process.exitCode) process.stdout.write(JSON.stringify(results));
