"""Reads the output of `sqpt-testing export COUNT SEED bigquery`, runs it on BigQuery and compares the results.

Usage: check.py PROJECT. Needs `gcloud` with a login.

Nothing here may cost money. The project must have no billing account, and the queries have their data inside them,
so BigQuery must count 0 bytes for each. The script stops with exit code 3 if anything else happens.
"""

import collections
import json
import re
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from concurrent.futures import ThreadPoolExecutor

PREFIX = "sqpt_check_"
# Other scripts for sqpt start their jobs with this
KNOWN = (PREFIX, "sqptguard_")
LOCATION = "US"
THREADS = 8
# Seconds. In GitHub Actions, a token can expire after 5 minutes
TOKEN_AGE = 180


class Stop(Exception):
    """Something that must not happen. Nothing else may run after it"""


def gcloud(*args):
    r = subprocess.run(["gcloud", *args], capture_output=True, text=True, timeout=120)
    if r.returncode:
        raise Stop(f"gcloud {' '.join(args)}: {r.stderr.strip()}")
    return r.stdout.strip()


class BigQuery:
    def __init__(self, project):
        self.project = project
        self.lock = threading.Lock()
        self.token, self.token_time = None, 0
        self.stopped = False

    def login(self):
        with self.lock:
            if self.token is None or time.time() - self.token_time > TOKEN_AGE:
                self.token, self.token_time = gcloud("auth", "print-access-token"), time.time()
            return self.token

    def call(self, path, body=None, **params):
        url = f"https://bigquery.googleapis.com/bigquery/v2/projects/{self.project}{path}?{urllib.parse.urlencode(params)}"
        headers = {"Authorization": f"Bearer {self.login()}", "Content-Type": "application/json"}
        request = urllib.request.Request(url, json.dumps(body).encode() if body else None, headers)
        try:
            with urllib.request.urlopen(request, timeout=120) as f:
                return json.load(f)
        except urllib.error.HTTPError as e:
            raise Stop(f"{path}: {e.code} {e.read().decode(errors='replace')[:500]}") from e

    def check_billing(self):
        info = json.loads(gcloud("billing", "projects", "describe", self.project, "--format=json"))
        # Anything but a clear answer counts as a billing account
        if info.get("billingEnabled") is not False or info.get("billingAccountName"):
            raise Stop(f"the project must have no billing account: {info}")

    def check_jobs(self):
        """Stops if something else used the project in the last 24 hours"""
        page = {}
        while True:
            start = int((time.time() - 24 * 60 * 60) * 1000)
            r = self.call("/jobs", allUsers="true", maxResults=1000, minCreationTime=start, **page)
            for job in r.get("jobs", []):
                name = job["jobReference"]["jobId"]
                if not name.startswith(KNOWN):
                    raise Stop(f"a job that is not from sqpt: {name}")
            if "nextPageToken" not in r:
                return
            page = {"pageToken": r["nextPageToken"]}

    def query(self, sql):
        """(rows, None) or (None, error)"""
        if self.stopped:
            raise Stop("stopped because of another query")
        try:
            return self.run(sql)
        except Exception:
            self.stopped = True
            raise

    def run(self, sql):
        job = PREFIX + uuid.uuid4().hex
        # BigQuery rejects a query that would read more than this
        query = {"query": sql, "useLegacySql": False, "maximumBytesBilled": "1"}
        reference = {"projectId": self.project, "location": LOCATION, "jobId": job}
        r = self.call("/jobs", {"jobReference": reference, "configuration": {"query": query}})
        while r["status"]["state"] != "DONE":
            time.sleep(0.3)
            r = self.call(f"/jobs/{job}", location=LOCATION)
        billed = int(r["statistics"].get("query", {}).get("totalBytesBilled", 0))
        if billed:
            raise Stop(f"{job} used {billed} bytes, but must use none")
        if error := r["status"].get("errorResult"):
            if error["reason"] not in ("invalidQuery", "invalid"):
                raise Stop(f"{job}: {error}")
            return None, error["message"]
        rows, page = [], {}
        while True:
            r = self.call(f"/queries/{job}", location=LOCATION, maxResults=10000, **page)
            rows += [[column["v"] for column in row["f"]] for row in r.get("rows", [])]
            if "pageToken" not in r:
                return rows, None
            page = {"pageToken": r["pageToken"]}


def same(want, got):
    if want is None or got is None:
        return want is got
    kind, v = want
    # Compare numbers by the integer part and the fraction without trailing zeros
    if kind == "n":
        return v == (re.sub(r"\.?0+$", "", got) if "." in got else got)
    if kind == "f":
        return abs(float(v) - float(got)) <= 1e-9 * max(1, abs(float(v)))
    return v == got


def mismatch(want, got):
    """Why the results differ, or None. `got` has the values of `value_sql`"""
    if isinstance(want, bool):
        return None if (got == ["0"]) == want else f"expected {'0 rows' if want else 'a violation'}, but got {got[0]} rows"
    rest = [list(json.loads(row).values()) for row in got]
    for w in want:
        i = next((i for i, row in enumerate(rest) if all(map(same, w, row))), None)
        if i is None:
            return f"missing row: {w} (result: {got})"
        rest.pop(i)
    return f"extra rows: {rest}" if rest else None


def part(number, sql, want):
    """The result of one query, with its number, so that one job can do all queries of a program"""
    value = "cast(count(*) as string)" if isinstance(want, bool) else "to_json_string(t)"
    return f"(select {number} as number, {value} as value from (\n{sql.strip().rstrip(';')}\n) as t)"


def compare(bigquery, line):
    """(number of queries, whether there was a division by zero, problems)"""
    program = json.loads(line)
    queries = program["queries"]
    if not queries:
        return 0, False, []
    sql = program["with"] + "\nunion all\n".join(part(i, *q) for i, q in enumerate(queries))
    rows, error = bigquery.query(sql)
    if error:
        # BigQuery can divide before a condition removes the rows with 0. This is an error, not a silently wrong value
        if error.startswith("division by zero"):
            return 0, True, []
        return 0, False, [f"{error}\n{sql}\n{program['text']}"]
    got = collections.defaultdict(list)
    for number, value in rows:
        got[int(number)].append(value)
    problems = ((mismatch(want, got[i]), q) for i, (q, want) in enumerate(queries))
    return len(queries), False, [f"{p}\n{program['with']}{q}\n{program['text']}" for p, q in problems if p]


def main():
    bigquery = BigQuery(sys.argv[1])
    lines = sys.stdin.read().splitlines()
    try:
        bigquery.check_billing()
        bigquery.check_jobs()
        with ThreadPoolExecutor(THREADS) as pool:
            results = list(pool.map(lambda line: compare(bigquery, line), lines))
        bigquery.check_billing()
    except Stop as e:
        print(f"STOPPED: {e}")
        return 3
    problems = [p for r in results for p in r[2]]
    for p in problems[:5]:
        print(f"[mismatch] {p}\n")
    print(
        f"BigQuery: generated programs: {len(lines)}, queries compared: {sum(r[0] for r in results)}, "
        f"divisions by zero: {sum(r[1] for r in results)}, problems: {len(problems)}, bytes used: 0"
    )
    # Also fail if nothing was read
    return 1 if problems or not lines else 0


if __name__ == "__main__":
    sys.exit(main())
