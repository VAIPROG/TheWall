/**
 * Local PostgreSQL benchmark after migrations 047–049.
 * WALL_BENCH_URL=postgres://localhost/thewall_test bun tests/backend/page_benchmark.ts
 * Requires CREATE SCHEMA. Only generated data in disposable tables is queried.
 * Timings cover COUNT + first page, excluding HTTP, auth and clan enrichment.
 */
import { SQL } from "bun";
import assert from "node:assert/strict";

const url = new URL(process.env.WALL_BENCH_URL ?? "about:blank");
if (!["postgres:", "postgresql:"].includes(url.protocol) ||
    !["localhost", "127.0.0.1", "[::1]"].includes(url.hostname) || url.search) {
  throw Error("Set WALL_BENCH_URL to a local, migrated PostgreSQL test database.");
}
const clients = 4;
const db = new SQL(url.href, { max: clients });
const schema = "bench_" + crypto.randomUUID().replaceAll("-", "");
const query = (sql: string) => db.unsafe(sql);
const indexes = [
  ["templates", "idx_templates_pending_review", "(created_at, id) WHERE status='pending'"],
  ["clans", "idx_clans_directory_order", "(created_at DESC, id)"],
  ["clans", "idx_clans_name_trgm", "USING gin (name gin_trgm_ops)"],
] as const;

async function seed() {
  for (const table of ["templates", "clans"]) {
    await query(`CREATE UNLOGGED TABLE ${schema}.${table} (LIKE public.${table} INCLUDING ALL)`);
  }
  // LIKE renames copied indexes. Match definitions, never drop a public index.
  for (const [table, name] of indexes) {
    const copies = await db`
      SELECT copy.indexname FROM pg_indexes copy
      JOIN pg_indexes original ON original.tablename=copy.tablename
        AND split_part(original.indexdef,' USING ',2)=split_part(copy.indexdef,' USING ',2)
      WHERE original.schemaname='public' AND original.indexname=${name}
        AND copy.schemaname=${schema} AND copy.tablename=${table}`;
    assert.equal(copies.length, 1, `Expected one copy of ${name}`);
    assert.match(copies[0].indexname, /^[a-z0-9_]+$/);
    await query(`DROP INDEX ${schema}.${copies[0].indexname}`);
  }
  await query(`INSERT INTO ${schema}.templates(user_id,name,x,y,share,scope,status,document,created_at)
    SELECT gen_random_uuid(),'template '||i,0,0,'','public',
      CASE WHEN i%20=0 THEN 'pending' ELSE 'approved' END,
      '{"templates":[{}]}',now()-(i/10)*interval '1 minute'
    FROM generate_series(1,100000) i`);
  await query(`INSERT INTO ${schema}.clans(source,external_id,name,discoverable,created_at)
    SELECT 'wall',i::text,CASE WHEN i%200=0 THEN 'Ocean ' ELSE 'Group ' END||i,
      i%7<>0,now()-(i/10)*interval '1 minute' FROM generate_series(1,20000) i`);
  for (const table of ["templates", "clans"]) await query(`VACUUM ANALYZE ${schema}.${table}`);
}

const cases = [
  ["queue", `FROM ${schema}.templates WHERE status='pending'`,
   "id,user_id,name,x,y,scale,scope,status,version,clan_id,verified_at,created_at,document IS NOT NULL AS has_document", "created_at,id"],
  ["directory", `FROM ${schema}.clans WHERE discoverable`, "*", "created_at DESC,id"],
  ["search", `FROM ${schema}.clans WHERE discoverable AND name ILIKE '%ocean%'`, "*", "created_at DESC,id"],
] as const;
const expected = new Map<string, string>();

async function measure(phase: string) {
  for (const [name, source, columns, order] of cases) {
    const count = `SELECT count(*) AS n ${source}`;
    const page = `SELECT ${columns} ${source} ORDER BY ${order} LIMIT 20`;
    const read = async () => {
      const n = (await query(count))[0].n;
      const ids = (await query(page)).map((row: { id: string }) => row.id);
      assert.equal(ids.length, 20);
      return JSON.stringify([String(n), ids]);
    };
    const signature = await read();
    if (phase === "before") expected.set(name, signature);
    assert.equal(signature, expected.get(name));
    const plan = (await query("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) " + page))[0]["QUERY PLAN"][0].Plan;
    const blocks = plan["Shared Hit Blocks"] + plan["Shared Read Blocks"];
    await Promise.all(Array.from({ length: clients }, read));
    const times: number[] = [];
    const start = performance.now();
    await Promise.all(Array.from({ length: clients }, async () => {
      for (let i = 0; i < 30; i++) {
        const t = performance.now();
        const actual = await read();
        times.push(performance.now() - t);
        assert.equal(actual, signature);
      }
    }));
    const elapsed = performance.now() - start;
    times.sort((a, b) => a - b);
    const percentile = (p: number) => times[Math.ceil(times.length * p) - 1].toFixed(2);
    console.log(phase, name, "p50 ms", percentile(.5), "p95 ms", percentile(.95),
      "pairs/s", Math.round(1000 * times.length / elapsed), "page blocks", blocks,
      "plan", plan.Plans[0]["Node Type"]);
  }
}

await query("CREATE SCHEMA " + schema);
try {
  await seed();
  await measure("before");
  for (const [table, name, definition] of indexes) {
    await query(`CREATE INDEX ${name} ON ${schema}.${table} ${definition}`);
    const [size] = await db`SELECT pg_size_pretty(pg_relation_size(${schema + "." + name}::regclass)) AS size`;
    console.log(name, size.size);
  }
  await measure("after");
} finally {
  await query("DROP SCHEMA " + schema + " CASCADE");
  await db.close();
}
