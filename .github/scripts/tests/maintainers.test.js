// Tests for the pull request automation scripts in this directory.
//
// Run with: node --test .github/scripts/tests/maintainers.test.js
//
// Only the outermost I/O is mocked: each script receives a `github` stand-in whose REST and
// pagination calls record what the script would send to GitHub, and a `core` stand-in that records
// log lines. The scripts themselves are loaded and executed unchanged.

const assert = require("node:assert/strict");
const { test } = require("node:test");

const { createPrivilegeChecker, MAINTAINERS } = require("../maintainers.js");
const prLimit = require("../pr-limit.js");

const repo = { owner: "DEEIX-AI", repo: "Winc" };
const guide = "https://github.com/DEEIX-AI/Winc/blob/HEAD/.github/CONTRIBUTING.md#pull-request-review";

function core() {
  return {
    lines: [],
    errors: [],
    failed: [],
    info(line) { this.lines.push(line); },
    error(line) { this.errors.push(line); },
    setFailed(line) { this.failed.push(line); },
  };
}

function pr(number, created_at, extra = {}) {
  return {
    number,
    created_at,
    state: "open",
    user: { login: "contributor", type: "User" },
    author_association: "CONTRIBUTOR",
    ...extra,
  };
}

function github({ open = [], comments = [], issues = [], permission = null, permissionError = null } = {}) {
  const calls = { comments: [], updates: [], createdComments: [], updatedComments: [], lists: [] };
  const api = {
    rest: {
      issues: {
        listComments: "listComments",
        createComment: (params) => { calls.createdComments.push(params); return Promise.resolve({}); },
        updateComment: (params) => { calls.updatedComments.push(params); return Promise.resolve({}); },
        listForRepo: "listForRepo",
      },
      pulls: {
        list: "list",
        update: (params) => { calls.updates.push(params); return Promise.resolve({}); },
      },
      repos: {
        getCollaboratorPermissionLevel: (params) => {
          calls.lists.push({ fn: "getCollaboratorPermissionLevel", params });
          if (permissionError) return Promise.reject(permissionError);
          return Promise.resolve({ data: { permission: permission ?? "read" } });
        },
      },
    },
  };
  api.paginate = (fn, params) => {
    calls.lists.push({ fn: fn?.name ?? fn, params });
    if (fn === api.rest.issues.listComments || fn === "listComments") return Promise.resolve(comments);
    if (fn === api.rest.issues.listForRepo || fn === "listForRepo") return Promise.resolve(issues);
    if (fn === api.rest.pulls.list || fn === "list") return Promise.resolve(open);
    return Promise.resolve([]);
  };
  return { github: api, calls };
}

function context(eventName, action, payload = {}) {
  return { eventName, repo, payload: { action, ...payload } };
}

// maintainers.js ------------------------------------------------------------

test("privilege checker exempts hard-coded maintainers, owners and members", async () => {
  const { github: api, calls } = github();
  const check = createPrivilegeChecker(api, repo, core());
  assert.equal(MAINTAINERS.has("chenyme"), true);
  assert.equal(await check("ChenYme"), true);
  assert.equal(await check("someone", "OWNER"), true);
  assert.equal(await check("someone", "MEMBER"), true);
  assert.equal(calls.lists.length, 0, "no API call is needed for these cases");
});

test("privilege checker resolves collaborator permissions once and caches them", async () => {
  const { github: api, calls } = github({ permission: "maintain" });
  const check = createPrivilegeChecker(api, repo, core());
  assert.equal(await check("Helper"), true);
  assert.equal(await check("HELPER"), true);
  assert.equal(calls.lists.filter((c) => c.fn === "getCollaboratorPermissionLevel").length, 1,
    "the second lookup is served from the cache");
  const { github: otherApi, calls: otherCalls } = github({ permission: "read" });
  const otherCheck = createPrivilegeChecker(otherApi, repo, core());
  assert.equal(await otherCheck("other", "NONE"), false);
  assert.equal(otherCalls.lists.filter((c) => c.fn === "getCollaboratorPermissionLevel").length, 1);
});

test("privilege checker degrades gracefully when the permission lookup fails", async () => {
  const { github: api } = github({ permissionError: new Error("no access") });
  const log = core();
  const check = createPrivilegeChecker(api, repo, log);
  assert.equal(await check("stranger"), false);
  assert.equal(log.lines[0], "Could not check collaborator permission for stranger: no access");
});

test("privilege checker treats write permission as unprivileged and empty names as false", async () => {
  const { github: api } = github({ permission: "write" });
  const check = createPrivilegeChecker(api, repo, core());
  assert.equal(await check("writer"), false);
  assert.equal(await check(""), false);
  assert.equal(await check(null), false);
});

// pr-limit.js: manual sweep -------------------------------------------------

test("manual sweep closes the newest excess pull requests and keeps the earliest two", async () => {
  const open = [
    pr(1, "2026-01-01T00:00:00Z"),
    pr(2, "2026-01-01T00:01:00Z"),
    pr(3, "2026-01-01T00:02:00Z"),
    pr(4, "2026-01-01T00:03:00Z"),
  ];
  const { github: api, calls } = github({ open });
  const log = core();
  await prLimit({ github: api, context: context("workflow_dispatch", undefined), core: log });
  assert.deepEqual(calls.updates.map((c) => c.pull_number), [3, 4]);
  assert.equal(calls.createdComments.length, 2);
  for (const comment of calls.createdComments) {
    assert.match(comment.body, /<!-- pr-limit -->/);
    assert.match(comment.body, /at most 2 open pull requests/);
    assert.match(comment.body, /currently open: #1, #2/);
    assert.match(comment.body, new RegExp(guide.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")));
  }
  assert.equal(log.lines.length, 2);
});

test("manual sweep exempts bots and privileged authors", async () => {
  const open = [
    pr(1, "2026-01-01T00:00:00Z", { user: { login: "bot[bot]", type: "Bot" } }),
    pr(2, "2026-01-01T00:01:00Z", { user: { login: "chenyme", type: "User" } }),
    pr(3, "2026-01-01T00:02:00Z", { author_association: "OWNER" }),
    pr(4, "2026-01-01T00:03:00Z"),
    pr(5, "2026-01-01T00:04:00Z"),
    pr(6, "2026-01-01T00:05:00Z"),
  ];
  const { github: api, calls } = github({ open });
  await prLimit({ github: api, context: context("workflow_dispatch", undefined), core: core() });
  assert.deepEqual(calls.updates.map((c) => c.pull_number), [6]);
});

test("manual sweep groups authors case-insensitively", async () => {
  const open = [
    pr(1, "2026-01-01T00:00:00Z", { user: { login: "Alice", type: "User" } }),
    pr(2, "2026-01-01T00:01:00Z", { user: { login: "alice", type: "User" } }),
    pr(3, "2026-01-01T00:02:00Z", { user: { login: "ALICE", type: "User" } }),
  ];
  const { github: api, calls } = github({ open, permission: "read" });
  await prLimit({ github: api, context: context("workflow_dispatch", undefined), core: core() });
  assert.deepEqual(calls.updates.map((c) => c.pull_number), [3]);
});

test("manual sweep does nothing when every author is within the limit", async () => {
  const open = [pr(1, "2026-01-01T00:00:00Z"), pr(2, "2026-01-01T00:01:00Z")];
  const { github: api, calls } = github({ open });
  await prLimit({ github: api, context: context("workflow_dispatch", undefined), core: core() });
  assert.equal(calls.updates.length, 0);
  assert.equal(calls.createdComments.length, 0);
});

test("manual sweep reuses an existing bot comment instead of posting a new one", async () => {
  const open = [pr(1, "2026-01-01T00:00:00Z"), pr(2, "2026-01-01T00:01:00Z"), pr(3, "2026-01-01T00:02:00Z")];
  const comments = [{ id: 9, user: { type: "Bot" }, body: "<!-- pr-limit -->\nold reason" }];
  const { github: api, calls } = github({ open, comments });
  await prLimit({ github: api, context: context("workflow_dispatch", undefined), core: core() });
  assert.equal(calls.createdComments.length, 0);
  assert.equal(calls.updatedComments.length, 1);
  assert.equal(calls.updatedComments[0].comment_id, 9);
  assert.match(calls.updatedComments[0].body, /at most 2 open pull requests/);
});

// pr-limit.js: pull_request_target events -----------------------------------

test("opened event closes the third concurrent pull request", async () => {
  const open = [pr(1, "2026-01-01T00:00:00Z"), pr(2, "2026-01-01T00:01:00Z"), pr(3, "2026-01-01T00:02:00Z")];
  const { github: api, calls } = github({ open, permission: "read" });
  const log = core();
  await prLimit({ github: api, context: context("pull_request_target", "opened", { pull_request: pr(3, "2026-01-01T00:02:00Z") }), core: log });
  assert.deepEqual(calls.updates.map((c) => c.pull_number), [3]);
  assert.match(log.lines[0], /exceeded 2 open PRs/);
});

test("opened event also enforces the 24-hour submission limit", async () => {
  const now = new Date("2026-01-02T00:00:00Z");
  const original = Date.now;
  Date.now = () => now.getTime();
  try {
    const recent = [
      { number: 11, created_at: "2026-01-01T23:00:00Z", state: "open", pull_request: {} },
      { number: 12, created_at: "2026-01-01T23:10:00Z", state: "open", pull_request: {} },
      { number: 13, created_at: "2026-01-01T23:20:00Z", state: "open", pull_request: {} },
    ];
    const { github: api, calls } = github({ open: [], issues: recent, permission: "read" });
    const log = core();
    await prLimit({
      github: api,
      context: context("pull_request_target", "opened", {
        pull_request: pr(14, "2026-01-01T23:30:00Z"),
        sender: { login: "contributor" },
      }),
      core: log,
    });
    assert.deepEqual(calls.updates.map((c) => c.pull_number), [14]);
    assert.match(calls.createdComments[0].body, /at most 3 pull requests within 24 hours/);
    assert.match(log.lines[0], /opened 4 PRs in 24h/);
  } finally {
    Date.now = original;
  }
});

test("daily limit skips excess pull requests that are already closed", async () => {
  const now = new Date("2026-01-02T00:00:00Z");
  const original = Date.now;
  Date.now = () => now.getTime();
  try {
    const recent = [
      { number: 11, created_at: "2026-01-01T22:00:00Z", state: "open", pull_request: {} },
      { number: 12, created_at: "2026-01-01T23:00:00Z", state: "open", pull_request: {} },
      { number: 13, created_at: "2026-01-01T23:10:00Z", state: "open", pull_request: {} },
      { number: 14, created_at: "2026-01-01T23:20:00Z", state: "closed", pull_request: {} },
    ];
    const { github: api, calls } = github({ open: [], issues: recent, permission: "read" });
    await prLimit({
      github: api,
      context: context("pull_request_target", "opened", { pull_request: pr(15, "2026-01-01T23:30:00Z") }),
      core: core(),
    });
    assert.deepEqual(calls.updates.map((c) => c.pull_number), [15]);
    assert.match(calls.createdComments[0].body, /at most 3 pull requests within 24 hours/);
  } finally {
    Date.now = original;
  }
});

test("maintainers, bots and manual reopen overrides are exempt", async () => {
  const cases = [
    { pull_request: pr(5, "2026-01-01T00:00:00Z", { user: { login: "bot[bot]", type: "Bot" } }) },
    { pull_request: pr(5, "2026-01-01T00:00:00Z", { user: { login: "chenyme", type: "User" } }) },
    { pull_request: pr(5, "2026-01-01T00:00:00Z", { author_association: "MEMBER" }) },
    { pull_request: pr(5, "2026-01-01T00:00:00Z", { state: "closed" }) },
    {
      pull_request: pr(5, "2026-01-01T00:00:00Z"),
      sender: { login: "chenyme" },
      action: "reopened",
    },
  ];
  for (const payload of cases) {
    const { github: api, calls } = github({ open: [1, 2, 3].map((n) => pr(n, `2026-01-01T00:0${n}:00Z`)) });
    const action = payload.action ?? "opened";
    await prLimit({ github: api, context: context("pull_request_target", action, payload), core: core() });
    assert.equal(calls.updates.length, 0, `unexpected writes for ${JSON.stringify(payload)}`);
  }
});

test("an identical existing bot comment is not updated again", async () => {
  const open = [pr(1, "2026-01-01T00:00:00Z"), pr(2, "2026-01-01T00:01:00Z"), pr(3, "2026-01-01T00:02:00Z")];
  const body = [
    "<!-- pr-limit -->",
    "Closing this pull request: contributors may have at most 2 open pull requests at a time (currently open: #1, #2). Please wait until an existing pull request is merged or closed, then reopen this one.",
    "",
    `See [Pull Request Review](${guide}).`,
  ].join("\n");
  const comments = [{ id: 7, user: { type: "Bot" }, body }];
  const { github: api, calls } = github({ open, comments });
  await prLimit({ github: api, context: context("workflow_dispatch", undefined), core: core() });
  assert.equal(calls.updatedComments.length, 0);
  assert.equal(calls.createdComments.length, 0);
  assert.equal(calls.updates.length, 1);
});
