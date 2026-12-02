import base64
import collections
from contextlib import contextmanager
import http.server
import json
import os
from pathlib import Path
import subprocess
import socket
import http.client
import threading
import tempfile
import time
import unittest
import warnings
from unittest.mock import patch
from urllib.parse import urlsplit, parse_qs
from datetime import datetime, timedelta, timezone

from synthetic_fit import START, EPOCH, archive, strength_activity

ROOT = Path(__file__).resolve().parents[1]
BINARY = os.environ.get("GARMIN_TEST_BINARY", ROOT / "target/debug/garmin-mcp")
TOKEN_PATH = "/personalapitoken-service/personal-api/personal-api-key/token"
PROFILE = "/userprofile-service/userprofile/settings"


def token():
    payload = base64.urlsafe_b64encode(json.dumps({"exp": int(time.time()) + 3600}).encode())
    return b"eyJhbGciOiJIUzI1NiJ9." + payload.rstrip(b"=") + b".test"


@contextmanager
def mock(*, responses=None, exchange=200):
    requests = collections.Counter()
    responses = responses or {}

    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            requests[self.path] += 1
            if self.path != TOKEN_PATH or self.headers.get("Authorization") != "ApiKey test-personal-key":
                return self.reply(403)
            self.reply(exchange, token())

        def do_GET(self):
            url = urlsplit(self.path)
            requests[url.path] += 1
            if self.headers.get("Authorization") != "Bearer " + token().decode():
                # Allow a second to tick between issuing the JWT and this request.
                if not self.headers.get("Authorization", "").startswith("Bearer eyJ"):
                    return self.reply(401)
            result = responses.get(url.path, (404, None))
            if callable(result):
                result = result(parse_qs(url.query))
            self.reply(*result)

        def reply(self, status, data=None, headers=None):
            if not isinstance(data, bytes):
                data = json.dumps(data).encode() if data is not None else b""
            self.send_response(status)
            self.send_header("Content-Length", str(len(data)))
            for key, value in (headers or {}).items():
                self.send_header(key, value)
            self.end_headers()
            self.wfile.write(data)

    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = threading.Thread(target=server.serve_forever)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}", requests
        finally:
            server.shutdown()
            thread.join()


@contextmanager
def stdio(url, **env):
    with subprocess.Popen([BINARY], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
                          env={**os.environ, "GARMIN_PERSONAL_API_KEY": "test-personal-key",
                               "GARMIN_PERSONAL_API_BASE_URL": url, **env}) as process:
        def rpc(method, params=None):
            process.stdin.write(json.dumps({"id": 1, "jsonrpc": "2.0", "method": method,
                                            "params": params or {}}) + "\n")
            process.stdin.flush()
            return json.loads(process.stdout.readline())["result"]
        yield rpc
        process.stdin.close()
        if process.wait(timeout=10) != 0:
            raise RuntimeError("stdio service failed")



@contextmanager
def http_service(url, **settings):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1",0))
        port = sock.getsockname()[1]
    env = {**os.environ,"GARMIN_PERSONAL_API_KEY":"test-personal-key",
           "GARMIN_PERSONAL_API_BASE_URL":url,**settings}
    with subprocess.Popen([BINARY,"--http",f"127.0.0.1:{port}"],env=env) as process:
        try:
            for _ in range(250):
                try:
                    with socket.create_connection(("127.0.0.1",port),timeout=.1):
                        break
                except OSError:
                    if process.poll() is not None:
                        raise RuntimeError("HTTP service exited during startup")
                    time.sleep(.02)
            else:
                raise RuntimeError("HTTP service did not listen")
            yield port
        finally:
            process.terminate()
            process.wait(timeout=10)


def http_rpc(port, method, params=None, *, version="2026-07-28", headers=None, verb="POST", notification=False):
    params = dict(params or {})
    request_headers = {"Content-Type":"application/json","Accept":"application/json, text/event-stream"}
    if version:
        request_headers["MCP-Protocol-Version"] = version
    if version and not version.startswith("2025"):
        params["_meta"] = {"io.modelcontextprotocol/protocolVersion":version,
                           "io.modelcontextprotocol/clientInfo":{"name":"offline-test","version":"1"},
                           "io.modelcontextprotocol/clientCapabilities":{}}
        request_headers["Mcp-Method"] = method
        if method == "tools/call":
            request_headers["Mcp-Name"] = params["name"]
    request_headers.update(headers or {})
    rpc = {"jsonrpc":"2.0","method":method,"params":params}
    if not notification:
        rpc["id"] = 1
    conn = http.client.HTTPConnection("127.0.0.1",port,timeout=60)
    try:
        conn.request(verb,"/mcp",json.dumps(rpc),request_headers)
        response = conn.getresponse()
        body = response.read()
        return response.status, response.headers, json.loads(body) if response.headers.get_content_type()=="application/json" else None
    finally:
        conn.close()

def call(rpc, name, **args):
    result = rpc("tools/call", {"name": name, "arguments": args})
    assert result["structuredContent"] == json.loads(result["content"][0]["text"])
    return result["structuredContent"]


class GarminOffline(unittest.TestCase):
    def setUp(self):
        cache = tempfile.TemporaryDirectory()
        self.addCleanup(cache.cleanup)
        environment = patch.dict(os.environ, {"GARMIN_CACHE_DIR":cache.name})
        environment.start()
        self.addCleanup(environment.stop)

    def test_day_refresh_reads_new_sync_and_measurement_times(self):
        path = "/usersummary-service/usersummary/daily"
        summary = {"totalSteps": 2000, "lastSyncTimestampGMT": "2026-12-02T18:00:05Z",
                   "wellnessEndTimeGmt": "2026-12-02T17:58:00Z"}
        with mock(responses={path: (200, summary)}) as (url, requests), stdio(url) as rpc:
            first = call(rpc, "garmin_day", date="2026-12-02")["data"]
            self.assertEqual(first["lastSyncAt"], "2026-12-02T18:00:05Z")
            self.assertEqual(first["wellnessThrough"], "2026-12-02T17:58:00Z")
            summary.update(totalSteps=3000, lastSyncTimestampGMT="2026-12-02T20:23:05.530Z",
                           wellnessEndTimeGmt="2026-12-02T20:22:00Z")
            self.assertEqual(call(rpc, "garmin_day", date="2026-12-02")["data"]["steps"], 2000)
            fresh = call(rpc, "garmin_day", date="2026-12-02", refresh=True)["data"]
            self.assertEqual(fresh["steps"], 3000)
            self.assertEqual(fresh["lastSyncAt"], "2026-12-02T20:23:05.530Z")
            self.assertEqual(fresh["wellnessThrough"], "2026-12-02T20:22:00Z")
            self.assertEqual(call(rpc, "garmin_day", date="2026-12-02")["data"]["steps"], 3000)
            self.assertEqual(requests[path], 2)

    def test_heart_rate_window_after_exercise_and_across_local_midnight(self):
        days = {
            "2026-12-02": [["2026-12-02T19:28:00Z", 107], ["2026-12-02T19:30:00Z", 112],
                           ["2026-12-02T19:48:00Z", 114], ["2026-12-02T19:50:00Z", 105],
                           ["2026-12-02T22:58:00Z", 65]],
            "2026-12-03": [["2026-12-02T23:00:00Z", 62], ["2026-12-02T23:02:00Z", 60],
                           ["2026-12-02T23:04:00Z", 59]],
        }
        def heart_rate(query):
            date = query["date"][0]
            return 200, {"calendarDate": date, "maxHeartRate": 999, "heartRateValues": days[date]}

        path = "/wellness-service/wellness/dailyHeartRate"
        with mock(responses={path: heart_rate}) as (url, requests), stdio(url, GARMIN_TIMEZONE="Europe/Warsaw") as rpc:
            exercise = call(rpc, "garmin_wellness_detail", dataset="heart_rate",
                            startTime="2026-12-02T20:30:00+01:00",
                            endTime="2026-12-02T20:50:00+01:00")["data"]
            self.assertEqual(exercise["samples"], days["2026-12-02"][1:4])
            self.assertNotIn("records", exercise)
            overnight_args = dict(dataset="heart_rate", pageSize=2,
                                  startTime="2026-12-02T23:58:00+01:00",
                                  endTime="2026-12-03T00:02:00+01:00")
            first = call(rpc, "garmin_wellness_detail", **overnight_args)
            self.assertEqual(first["data"]["samples"], [days["2026-12-02"][-1], days["2026-12-03"][0]])
            self.assertEqual(first["data"]["coverage"]["sampleCount"], 3)
            second = call(rpc, "garmin_wellness_detail", **overnight_args, cursor=first["nextCursor"])
            self.assertEqual(second["data"]["samples"], days["2026-12-03"][1:2])
            self.assertNotIn("nextCursor", second)
            self.assertEqual(requests[path], 2)

    def test_stateless_http_discovery_catalog_negotiation_and_tool_call(self):
        names = {"garmin_day","garmin_recovery","garmin_trends","garmin_wellness_detail","garmin_nutrition",
                 "garmin_activities","garmin_activity","garmin_strength_sets","garmin_reference"}
        with mock(responses={PROFILE:(200,{"measurementSystem":"metric"})}) as (url,_):
            with http_service(url) as port:
                status, headers, body = http_rpc(port,"server/discover")
                self.assertEqual(status,200)
                self.assertEqual(body["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],"garmin-mcp")
                self.assertNotIn("Mcp-Session-Id",headers)
                _,_,body = http_rpc(port,"tools/list")
                self.assertEqual(body["result"]["resultType"],"complete")
                self.assertEqual({tool["name"] for tool in body["result"]["tools"]},names)
                for tool in body["result"]["tools"]:
                    self.assertTrue(tool["outputSchema"]["properties"]["data"]["properties"])
                    self.assertTrue(tool["annotations"]["readOnlyHint"])
                    self.assertIn("inputSchema",tool)
                    self.assertIn("outputSchema",tool)
                params = {"name":"garmin_reference","arguments":{"section":"profile"}}
                status,_,body = http_rpc(port,"tools/call",params,
                                          headers={"Mcp-Name":"=?base64?Z2FybWluX3JlZmVyZW5jZQ==?="})
                self.assertEqual(status,200)
                self.assertEqual(body["result"]["resultType"],"complete")
                self.assertEqual(body["result"]["structuredContent"]["status"],"ok")
                status,_,body = http_rpc(port,"tools/call",params,headers={"Mcp-Name":"garmin_day"})
                self.assertEqual((status,body["error"]["code"]),(400,-32020))
                status,_,body = http_rpc(port,"tools/list",version="2099-01-01")
                self.assertEqual((status,body["error"]["code"]),(400,-32022))
                self.assertIn("2026-07-28",body["error"]["data"]["supported"])
                self.assertEqual(http_rpc(port,"tools/list",headers={"Origin":"https://untrusted.example"},verb="GET")[0],403)
                self.assertEqual(http_rpc(port,"tools/list",verb="GET")[0],405)
                status,_,body = http_rpc(port,"initialize",{"protocolVersion":"2025-11-25"},version=None)
                self.assertEqual((status,body["result"]["protocolVersion"]),(200,"2025-11-25"))
                self.assertEqual(http_rpc(port,"notifications/initialized",version="2025-11-25",notification=True)[0],202)
                status,_,body = http_rpc(port,"tools/call",params,version="2025-11-25")
                self.assertEqual(status,200)
                self.assertNotIn("resultType",body["result"])

    def test_strength_uses_fit_precision_half_open_hr_intervals_and_shared_cache(self):
        id = "9007199254740993"
        endpoint = f"/download-service/files/activity/{id}"
        fit = strength_activity()
        with tempfile.TemporaryDirectory() as scoped:
            cache = {"GARMIN_CACHE_DIR":scoped}
            with mock(responses={endpoint:(200,archive(fit))}) as (url, requests):
                with stdio(url,**cache) as rpc:
                    args = {"activityId":id,"pageSize":1}
                    first = call(rpc,"garmin_strength_sets",**args)
                    self.assertEqual(first["data"]["totals"],{"workSets":2,"restSets":1,"reps":13,
                                     "maxWeightKg":60.0625,"volumeKg":480.5})
                    work = first["data"]["sets"][0]
                    self.assertEqual(work,{"index":1,"type":"work",
                        "start":datetime.fromtimestamp(START+EPOCH,timezone.utc).isoformat().replace("+00:00","Z"),
                        "durationSec":3,"category":"squat","exercise":"barbell_back_squat","reps":8,
                        "weightKg":60.0625,"avgHrBpm":101,"maxHrBpm":102})
                    second = call(rpc,"garmin_strength_sets",cursor=first["nextCursor"],**args)
                    rest = second["data"]["sets"][0]
                    self.assertEqual(rest["avgHrBpm"],126.67)
                    self.assertEqual(rest["maxHrBpm"],150)
                    self.assertNotIn("category",rest)
                    self.assertNotIn("totals",second["data"])
                    third = call(rpc,"garmin_strength_sets",cursor=second["nextCursor"],**args)
                    work = third["data"]["sets"][0]
                    self.assertEqual(work["category"],"deadlift")
                    self.assertEqual(work["weightKg"],0)
                    self.assertNotIn("exercise",work)
                    self.assertNotIn("avgHrBpm",work)
                    self.assertNotIn("nextCursor",third)
                with stdio(url,**cache) as rpc:
                    self.assertEqual(call(rpc,"garmin_strength_sets",activityId=id)["status"],"ok")
                self.assertEqual(requests[endpoint],1)
                [entry] = list(Path(scoped).glob("*.fit"))
                self.assertEqual(entry.read_bytes(),fit)
                self.assertFalse(list(Path(scoped).glob("*.zip")))

    def test_fit_and_json_share_the_same_cache_byte_limit(self):
        fit = strength_activity()
        profile = {"measurementSystem":"x"*100}
        hard = len(fit)+len(json.dumps(profile).encode())
        endpoint = "/download-service/files/activity/81"
        with mock(responses={PROFILE:(200,profile),endpoint:(200,archive(fit))}) as (url, requests):
            with stdio(url,GARMIN_CACHE_MAX_BYTES=str(hard),GARMIN_CACHE_TARGET_BYTES=str(hard-1)) as rpc:
                self.assertEqual(call(rpc,"garmin_reference",section="profile")["status"],"ok")
                self.assertEqual(call(rpc,"garmin_strength_sets",activityId="81")["status"],"ok")
                self.assertFalse(list(Path(os.environ["GARMIN_CACHE_DIR"]).glob("*.json")))
                self.assertEqual(call(rpc,"garmin_reference",section="profile")["status"],"ok")
            self.assertEqual(requests[PROFILE],2)

    def test_strength_rejects_an_archive_with_duplicate_fit_entries(self):
        fit = strength_activity()
        with warnings.catch_warnings():
            warnings.simplefilter("ignore", UserWarning)
            duplicate = archive(fit,extras=[("123456_ACTIVITY.FIT",fit)])
        with mock(responses={"/download-service/files/activity/45":(200,duplicate)}) as (url,_):
            with stdio(url) as rpc:
                self.assertEqual(call(rpc,"garmin_strength_sets",activityId="45")["code"],"fit_unreadable")

    def test_strength_limits_zip_and_fit_and_keeps_corrupt_fit_out_of_cache(self):
        id = "42"
        endpoint = f"/download-service/files/activity/{id}"
        fit = strength_activity()
        with tempfile.TemporaryDirectory() as scoped:
            for body, settings, code in [
                (archive(fit), {"GARMIN_FIT_ZIP_MAX_BYTES":"64"}, "fit_too_large"),
                (archive(fit), {"GARMIN_FIT_MAX_BYTES":"64"}, "fit_too_large"),
                (archive(fit[:-1]+bytes([fit[-1]^255])), {}, "fit_unreadable"),
            ]:
                with mock(responses={endpoint:(200,body)}) as (url,requests):
                    with stdio(url,GARMIN_CACHE_DIR=scoped,**settings) as rpc:
                        self.assertEqual(call(rpc,"garmin_strength_sets",activityId=id)["code"],code)
                        self.assertEqual(call(rpc,"garmin_strength_sets",activityId=id)["code"],code)
                    self.assertEqual(requests[endpoint],2)
                    self.assertFalse(list(Path(scoped).glob("*.fit")))

    def test_reference_fetches_cycle_only_when_selected_and_omits_baby_movement_by_default(self):
        day = "2026-11-30"
        dayview = f"/periodichealth-service/menstrualcycle/dayview/{day}"
        summary = f"/periodichealth-service/menstrualcycle/summary/{day}"
        def full_view(query):
            self.assertEqual(query["skipbm"],["true"])
            self.assertEqual(query["todayDate"],["2026-12-01"])
            self.assertEqual(query["includeAnalysis"],["true"])
            return 200, {"dayLog":{"mood":"content"}}
        with mock(responses={PROFILE:(200,{"measurementSystem":"metric"}),
                             summary:(200,{"dayInCycle":3}),dayview:full_view}) as (url, requests):
            with stdio(url) as rpc:
                self.assertEqual(call(rpc,"garmin_reference",section="profile")["status"],"ok")
                self.assertEqual(requests[summary],0)
                data = call(rpc,"garmin_reference",section="menstrual_cycle",date=day,detail="full",
                            todayDate="2026-12-01",includeAnalysis=True)["data"]
                self.assertEqual(data["summary"]["dayInCycle"],3)
                self.assertEqual(data["dayView"]["dayLog"]["mood"],"content")

    def test_reference_pages_activity_type_keys_and_reports_fitness_age(self):
        day = "2026-11-30"
        with mock(responses={"/activity-service/activity/activityTypes/simple":(200,[
                {"key":"running"},{"key":"trail_running","parent":"running"}]),
                f"/fitnessage-service/fitnessage/v2/{day}":(200,[
                    {"fitnessAge":35,"chronologicalAge":39,"components":{"weight":{"value":75}}}])}) as (url,_):
            with stdio(url) as rpc:
                args = {"section":"activity_types","pageSize":1}
                first = call(rpc,"garmin_reference",**args)
                self.assertEqual(first["data"]["activityTypes"],[{"key":"running"}])
                second = call(rpc,"garmin_reference",cursor=first["nextCursor"],**args)
                self.assertEqual(second["data"]["activityTypes"],[{"key":"trail_running","parent":"running"}])
                data = call(rpc,"garmin_reference",section="fitness_age",date=day)["data"]
                self.assertEqual(data,{"section":"fitness_age","date":day,"fitnessAgeYears":35,"chronologicalAgeYears":39})

    def test_reference_accepts_single_fitness_age_record_from_garmin(self):
        day = "2026-11-30"
        def fitness_age(query):
            self.assertEqual(query["fullHistoryScan"], ["false"])
            return 200, {"fitnessAge":35.5,"chronologicalAge":39,
                         "lastUpdated":"2026-11-29T18:00:00Z",
                         "components":{"bmi":{"value":23}}}
        with mock(responses={f"/fitnessage-service/fitnessage/v2/{day}":fitness_age}) as (url,_):
            with stdio(url) as rpc:
                args = {"section":"fitness_age","date":day,"fullHistoryScan":False}
                summary = call(rpc,"garmin_reference",**args)
                self.assertEqual(summary, {"status":"ok","data":{
                    "section":"fitness_age","date":day,"fitnessAgeYears":35.5,"chronologicalAgeYears":39}})
                full = call(rpc,"garmin_reference",**args,detail="full")
                self.assertEqual(full["data"]["components"], {"bmi":{"value":23}})

    def test_nutrition_compares_each_nutrient_only_when_a_positive_goal_and_intake_are_supplied(self):
        day1, day2 = "2026-11-29", "2026-11-30"
        def meal_day(query):
            self.assertEqual(query["mealId"], ["9007199254740993"])
            return 200, {"dailyNutritionContent":{"calories":2999},"mealDetails":[
                         {"meal":{"mealId":9007199254740993,"mealName":"Lunch"},
                          "mealNutritionContent":{"calories":700},"mealNutritionGoals":{"calories":800},
                          "loggedFoods":[{"id":9007199254740994,"servingQty":1.5,
                                          "foodMetaData":{"foodName":"Rice"},
                                          "nutritionContent":{"calories":200,"protein":3,"sodium":10}},
                                         {"id":9007199254740995,"foodMetaData":{"foodName":"Tea"}}]}]}
        def first_day(query):
            if "mealId" in query:
                return meal_day(query)
            return 200, {"dailyNutritionContent":{"calories":2000,"protein":0,"carbs":300},
                         "dailyNutritionGoals":{"calories":2000,"protein":100,"carbs":0}}
        paths = {f"/nutrition-service/food/logs/{day1}":first_day,
                 f"/nutrition-service/food/logs/{day2}":(200,{
                     "dailyNutritionContent":{"calories":1900,"fat":80},
                     "dailyNutritionGoals":{"calories":2000,"protein":110,"fat":80}})}
        with mock(responses=paths) as (url,_):
            with stdio(url) as rpc:
                total = call(rpc,"garmin_nutrition",startDate=day1,endDate=day2)["data"]
                self.assertEqual(total["goalDays"],{"kcal":{"atOrAbove":1,"compared":2},
                                 "proteinG":{"atOrAbove":0,"compared":1},"fatG":{"atOrAbove":1,"compared":1}})
                args = {"date":day1,"mealId":"9007199254740993","detail":"full","pageSize":1}
                first = call(rpc,"garmin_nutrition",**args)
                self.assertEqual(first["data"]["days"][0]["intake"],{"kcal":700})
                self.assertEqual(first["data"]["days"][0]["goals"],{"kcal":800})
                self.assertEqual(first["data"]["foodEntries"][0]["id"],"9007199254740994")
                self.assertEqual(first["data"]["foodEntries"][0]["servings"],1.5)
                second = call(rpc,"garmin_nutrition",cursor=first["nextCursor"],**args)
                self.assertNotIn("days",second["data"])
                self.assertEqual(second["data"]["foodEntries"][0]["name"],"Tea")

    def test_wellness_pages_all_day_hr_at_record_boundaries_and_retains_zero(self):
        day = "2026-11-30"
        hr = {"calendarDate":{"localDate":day},"heartRateValues":[[1795993200000,58],[1795993320000,0],[1795993440000,None]]}
        with mock(responses={"/wellness-service/wellness/dailyHeartRate":(200,hr),
                             f"/hrv-service/hrv/{day}":(204,None)}) as (url,_):
            with stdio(url) as rpc:
                args = {"dataset":"heart_rate","date":day,"detail":"full","pageSize":1}
                first = call(rpc,"garmin_wellness_detail",**args)
                self.assertEqual(first["data"]["columns"],["time","bpm"])
                self.assertEqual(first["data"]["samples"][0],["2026-11-29T23:00:00Z",58])
                second = call(rpc,"garmin_wellness_detail",cursor=first["nextCursor"],**args)
                self.assertEqual(second["data"]["samples"][0][1],0)
                self.assertNotIn("nextCursor",second)
                self.assertEqual(call(rpc,"garmin_wellness_detail",dataset="hrv",date=day),
                                 {"status":"no_data","missing":[{"component":"hrv","reason":"upstream_204"}]})

    def test_full_heart_rate_pages_flagged_readings_after_regular_samples(self):
        day = "2026-11-30"
        hr = {"calendarDate":{"localDate":day},"heartRateValues":[[1795993200000,58]],
              "abnormalHRValuesArray":[[1795993320000,160,"high"]]}
        with mock(responses={"/wellness-service/wellness/dailyHeartRate":(200,hr)}) as (url,_):
            with stdio(url) as rpc:
                args = {"dataset":"heart_rate","date":day,"detail":"full","pageSize":1}
                first = call(rpc,"garmin_wellness_detail",**args)
                self.assertEqual(first["data"]["samples"][0],["2026-11-29T23:00:00Z",58])
                second = call(rpc,"garmin_wellness_detail",cursor=first["nextCursor"],**args)
                self.assertEqual(second["data"]["abnormalSamples"],[["2026-11-29T23:02:00Z",160,"high"]])
                self.assertNotIn("nextCursor",second)

    def test_full_wellness_weight_keeps_every_weigh_in_and_body_composition(self):
        day = "2026-11-30"
        samples = [{"calendarDate":day,"weight":81.5,"bodyFat":17.5,"timestampGMT":1795993200000},
                   {"calendarDate":day,"weight":80,"bodyFat":0}]
        with mock(responses={f"/weight-service/weight/all/{day}/{day}":(200,samples)}) as (url,_):
            with stdio(url) as rpc:
                args = {"dataset":"weight","date":day,"detail":"full","pageSize":1}
                first = call(rpc,"garmin_wellness_detail",**args)
                self.assertEqual(first["data"]["records"][0]["weight"],81.5)
                self.assertEqual(first["data"]["records"][0]["timestampGMT"],"2026-11-29T23:00:00Z")
                second = call(rpc,"garmin_wellness_detail",cursor=first["nextCursor"],**args)
                self.assertEqual(second["data"]["records"][0]["bodyFat"],0)
                self.assertNotIn("nextCursor",second)

    def test_trends_use_observed_days_goals_ties_categories_and_full_page_scope(self):
        start, end = "2026-11-23", "2026-11-29"
        days = [f"2026-11-{n}" for n in range(23, 30)]
        summary = [{"calendarDate":day,"intensityMinutes":{"moderate":10,"vigorous":5,"goal":140},
                    "stress":{"avgLevel":30},"heartRate":{"restingValue":50+i}}
                   for i,day in enumerate(days)]
        paths = {"/usersummary-service/v2/dailysummaries":(200,{"data":summary}),
                 f"/usersummary-service/stats/steps/daily/{start}/{end}":(200,[
                     {"calendarDate":start,"totalSteps":0,"stepGoal":8000},
                     {"calendarDate":end,"totalSteps":8000,"stepGoal":8000}]),
                 f"/metrics-service/metrics/maxmet/daily/{start}/{end}":(200,[
                     {"generic":{"calendarDate":start,"vo2MaxPreciseValue":47.5}},
                     {"generic":{"calendarDate":end,"vo2MaxValue":49},
                      "cycling":{"calendarDate":end,"vo2MaxValue":50}}]),
                 f"/hrv-service/hrv/daily/{start}/{end}":(204,None)}
        with mock(responses=paths) as (url,_):
            args = {"startDate":start,"endDate":end,"detail":"full","pageSize":1,
                    "metrics":["steps","intensity_minutes","vo2max","stress","resting_hr","overnight_hrv"]}
            with stdio(url) as rpc:
                first = call(rpc,"garmin_trends",**args)
                self.assertEqual(first["missing"],[{"component":"overnight_hrv","reason":"upstream_204"}])
                stats = first["data"]["stats"]
                self.assertEqual(stats["steps"],{"coverageDays":2,"total":8000,"avgPerDay":4000,"goalDays":{"met":1,"compared":2}})
                self.assertEqual(stats["intensity_minutes"],{"coverageDays":7,"total":140,
                                 "moderateTotal":70,"vigorousTotal":35,"goalWeeks":{"met":1,"compared":1}})
                self.assertEqual(stats["stress"]["highestDay"],{"date":end,"value":30})
                self.assertEqual(stats["resting_hr"]["median"],53)
                self.assertEqual(stats["vo2max"]["generic"]["change"],1.5)
                self.assertEqual(stats["vo2max"]["cycling"],{"coverageDays":1,"latest":{"date":end,"value":50}})
                self.assertEqual(first["data"]["series"],[{"metric":"intensity_minutes","date":start,"value":20}])
                second = call(rpc,"garmin_trends",cursor=first["nextCursor"],**args)
                self.assertNotIn("stats",second["data"])
                self.assertEqual(second["data"]["series"][0]["metric"],"resting_hr")

    def test_raw_record_schema_explains_units_and_links_to_public_reference(self):
        with stdio("http://127.0.0.1:1") as rpc:
            catalog = {tool["name"]:tool for tool in rpc("tools/list")["tools"]}
        self.assertFalse("api/openapi.json" in json.dumps(catalog),"Catalog refers to a local repository file")

        def fields(tool):
            return catalog[tool]["outputSchema"]["properties"]["data"]["properties"]

        activity = fields("garmin_activities")["activities"]["items"]["properties"]["details"]
        wellness = fields("garmin_wellness_detail")["records"]["items"]
        nutrition = fields("garmin_nutrition")["foodEntries"]["items"]["properties"]["nutrientsPerServing"]
        for schema, unit in [(activity,"seconds"),(wellness,"percent"),(nutrition,"kcal")]:
            with self.subTest(unit=unit):
                self.assertIn(unit,schema["description"])
                self.assertIn("https://developer.garmin.com/",schema["description"])

    def test_trend_catalog_describes_units_for_summaries_and_daily_series(self):
        with stdio("http://127.0.0.1:1") as rpc:
            catalog = {tool["name"]:tool for tool in rpc("tools/list")["tools"]}
        output = catalog["garmin_trends"]["outputSchema"]["properties"]["data"]["properties"]
        metrics = output["stats"]["properties"]
        series = output["series"]["items"]["properties"]["value"]["description"]
        measurements = [
            ("steps",("avgPerDay",),"steps"), ("hydration",("avgPerDay",),"mL"),
            ("calories_burned",("avgPerDay",),"kcal"), ("calories_burned",("total",),"kcal"),
            ("active_calories",("total",),"kcal"),
            ("intensity_minutes",("vigorousTotal",),"minutes"),
            ("activity_count",("total",),"activities"), ("activity_duration",("total",),"seconds"),
            ("activity_distance",("total",),"metres"), ("stress",("highestDay","value"),"points"),
            ("body_battery_end",("avg",),"points"), ("resting_hr",("latest","value"),"bpm"),
            ("sleep_duration",("avg",),"seconds"), ("sleep_score",("avg",),"points"),
            ("overnight_hrv",("median",),"milliseconds"), ("sleep_spo2",("avg",),"percent"),
            ("sleep_respiration",("avg",),"breaths/min"), ("weight",("change",),"kg"),
            ("vo2max",("latest","value"),"mL/kg/min"),
        ]
        for metric, fields, unit in measurements:
            with self.subTest(metric=metric):
                schema = metrics[metric]
                if metric == "vo2max":
                    schema = schema["additionalProperties"]
                for field in fields:
                    schema = schema["properties"][field]
                self.assertIn(unit,schema["description"])
                series_unit = "credited minutes" if metric == "intensity_minutes" else unit
                self.assertIn(f"{metric} ({series_unit})",series)

    def test_activity_and_trend_output_rounds_after_aggregation(self):
        start, end = "2026-11-23", "2026-11-29"
        duration = 8113.113037109375
        activities = [{"activityId":i,"duration":value,"startTimeLocal":start+"T17:10:00"}
                      for i,value in enumerate([duration, 0.0004, 0.0004],1)]
        steps = [{"calendarDate":f"2026-11-{n}","totalSteps":700 if n < 29 else 730}
                 for n in range(23,30)]
        paths = {"/activitylist-service/activities/search/activities":(200,activities),
                 f"/usersummary-service/stats/steps/daily/{start}/{end}":(200,steps)}
        with mock(responses=paths) as (url,_):
            with stdio(url) as rpc:
                first = call(rpc,"garmin_activities",detail="full")["data"]["activities"][0]
                self.assertEqual(first["durationSec"],8113.113)
                self.assertEqual(first["details"]["duration"],duration)
                result = rpc("tools/call",{"name":"garmin_trends","arguments":{
                    "startDate":start,"endDate":end,"metrics":["steps","activity_duration"],"detail":"full"}})
                data = result["structuredContent"]["data"]
                self.assertEqual(data["stats"]["steps"]["avgPerDay"],704.286)
                self.assertEqual(data["stats"]["activity_duration"]["total"],8113.114)
                self.assertEqual(data["series"][0]["value"],8113.114)
                self.assertIn('"total":4930}',result["content"][0]["text"])
                self.assertEqual(json.loads(result["content"][0]["text"]),result["structuredContent"])

    def test_activity_trends_distinguish_zeros_missing_values_children_and_failed_pages(self):
        start, end = "2026-11-28", "2026-11-30"
        def search(query):
            self.assertEqual(query["activityType"], ["running"])
            self.assertEqual(query["excludeChildren"], ["true"])
            offset = int(query["start"][0])
            self.assertEqual(int(query["limit"][0]),99)
            if offset == 0:
                return 200, [{"activityId":i,"startTimeLocal":start+"T08:00:00","duration":10,"distance":1}
                             for i in range(1,99)] + [{"activityId":999,"parentId":98,"startTimeLocal":start+"T08:00:00",
                                                       "duration":300,"distance":500}]
            return 200, [{"activityId":1000,"startTimeLocal":end+"T08:00:00","duration":0}]
        activity_path = "/activitylist-service/activities/search/activities"
        args = {"startDate":start,"endDate":end,"activityType":"running",
                "metrics":["activity_count","activity_duration","activity_distance"]}
        with mock(responses={activity_path:search}) as (url,_):
            with stdio(url) as rpc:
                stats = call(rpc,"garmin_trends",**args)["data"]["stats"]
                self.assertEqual(stats["activity_count"],{"coverageDays":3,"total":99,"activeDays":2})
                self.assertEqual(stats["activity_duration"],{"coverageDays":3,"total":980,"activitiesWithValue":99,"matchedActivities":99})
                self.assertEqual(stats["activity_distance"],{"coverageDays":2,"total":98,"activitiesWithValue":98,"matchedActivities":99})
        with mock(responses={activity_path:lambda query: search(query) if query["start"]==["0"] else (429,None,{"Retry-After":"9"})}) as (url,_):
            with stdio(url) as rpc:
                self.assertEqual(call(rpc,"garmin_trends",**args),
                                 {"code":"rate_limited","message":"Garmin rate limited this request. Wait and retry.","retryAfterSeconds":9})

    def test_calorie_trends_sum_observed_days_independently(self):
        today = datetime.now(timezone.utc).date()
        first, second, last = [(today - timedelta(days=offset)).isoformat() for offset in (2,1,0)]
        daily = [
            {"calendarDate":first,"calories":{"burnedTotal":2250,"burnedActive":0}},
            {"calendarDate":second,"calories":{"burnedTotal":None,"burnedActive":450}},
            {"calendarDate":last,"calories":{"burnedTotal":1000,"burnedActive":-1}},
        ]
        with mock(responses={"/usersummary-service/v2/dailysummaries":(200,{"data":daily})}) as (url,_):
            with stdio(url,GARMIN_TIMEZONE="UTC") as rpc:
                result = call(rpc,"garmin_trends",startDate=first,endDate=last,
                              metrics=["calories_burned","active_calories"],detail="full")
        self.assertEqual(result["status"],"ok")
        self.assertTrue(result["data"]["includesInProgressDay"])
        self.assertEqual(result["data"]["stats"], {
            "calories_burned":{"coverageDays":2,"total":3250,"avgPerDay":1625},
            "active_calories":{"coverageDays":2,"total":450,"avgPerDay":225},
        })
        self.assertEqual(result["data"]["series"], [
            {"metric":"active_calories","date":first,"value":0},
            {"metric":"calories_burned","date":first,"value":2250},
            {"metric":"active_calories","date":second,"value":450},
            {"metric":"calories_burned","date":last,"value":1000},
        ])

    def test_body_battery_trend_uses_latest_value_only_on_completed_days(self):
        today = datetime.now(timezone.utc).date()
        start, previous, missing, end = [
            str(today - timedelta(days=offset)) for offset in (3, 2, 1, 0)
        ]
        daily = [
            {"calendarDate":start,"bodyBattery":{"endOfDayValue":15,"latestValue":38}},
            {"calendarDate":previous,"bodyBattery":{"latestValue":25}},
            {"calendarDate":missing,"bodyBattery":{"latestValue":-1}},
            {"calendarDate":end,"bodyBattery":{"latestValue":40}},
        ]
        with mock(responses={"/usersummary-service/v2/dailysummaries":(200,{"data":daily})}) as (url,_):
            with stdio(url,GARMIN_TIMEZONE="UTC") as rpc:
                result = call(rpc,"garmin_trends",startDate=start,endDate=end,
                              metrics=["body_battery_end"],detail="full")
                self.assertEqual(result["status"],"ok")
                self.assertTrue(result["data"]["includesInProgressDay"])
                self.assertEqual(result["data"]["stats"]["body_battery_end"],{"coverageDays":2,"avg":20})
                self.assertEqual(result["data"]["series"],[
                    {"metric":"body_battery_end","date":start,"value":15},
                    {"metric":"body_battery_end","date":previous,"value":25},
                ])

    def test_day_catalog_distinguishes_daily_intensity_credit_from_weekly_goal(self):
        with stdio("http://127.0.0.1:1") as rpc:
            day = next(tool for tool in rpc("tools/list")["tools"] if tool["name"] == "garmin_day")
        properties = day["outputSchema"]["properties"]["data"]["properties"]
        self.assertIn("weekly",properties["intensityMinutesGoal"]["description"])
        self.assertIn("for this day",properties["intensityMinutes"]["description"])

    def test_day_keeps_zero_metrics_and_counts_both_activity_sources(self):
        day = (datetime.now(timezone.utc).date() - timedelta(days=1)).isoformat()
        def daily(query):
            self.assertEqual(query["calendarDate"], [day])
            return 200, {"totalSteps":0,"dailyStepGoal":9000,"totalKilocalories":2200,
                         "activeKilocalories":0,"bmrKilocalories":2200,
                         "bodyBatteryMostRecentValue":35,"moderateIntensityMinutes":10,
                         "vigorousIntensityMinutes":12,"intensityMinutesGoal":150}
        hydration = {"calendarDate":day,"valueInML":0,"goalInML":2000}
        paths = {"/usersummary-service/usersummary/daily":daily,
                 f"/usersummary-service/stats/hydration/daily/{day}/{day}":(200,[hydration]),
                 f"/wellnessactivity-service/activity/summary/range/{day}/{day}":(200,[{"activityName":"Meditation"}]),
                 "/activitylist-service/activities/search/activities":(200,[{"activityId":4}])}
        with mock(responses=paths) as (url, _):
            with stdio(url,GARMIN_TIMEZONE="UTC") as rpc:
                self.assertEqual(call(rpc, "garmin_day", date=day)["data"], {
                    "date":day,"inProgress":False,"steps":0,"stepsGoal":9000,"caloriesBurnedKcal":2200,
                    "activeCaloriesKcal":0,"restingCaloriesKcal":2200,
                    "bodyBatteryEnd":35,"intensityMinutes":34,"intensityMinutesGoal":150,"recordedActivityCount":1,
                    "wellnessActivityCount":1,"hydrationMl":0,"hydrationGoalMl":2000})

    def test_day_marks_today_in_the_configured_timezone_and_keeps_missing_values(self):
        day = datetime.now(timezone(timedelta(hours=14))).date().isoformat()
        summary_path = "/usersummary-service/usersummary/daily"
        def daily(query):
            self.assertEqual(query["calendarDate"], [day])
            return 200, {"totalKilocalories":1700,"activeKilocalories":-1,
                         "bmrKilocalories":None,"bodyBatteryMostRecentValue":35}
        paths = {summary_path:daily,
                 f"/usersummary-service/stats/hydration/daily/{day}/{day}":(204,None),
                 f"/wellnessactivity-service/activity/summary/range/{day}/{day}":(204,None),
                 "/activitylist-service/activities/search/activities":(204,None)}
        with mock(responses=paths) as (url, _):
            with stdio(url,GARMIN_TIMEZONE="Pacific/Kiritimati") as rpc:
                result = call(rpc,"garmin_day")
                self.assertEqual(result["status"],"partial")
                self.assertEqual(result["data"], {
                    "date":day,"inProgress":True,"caloriesBurnedKcal":1700,"bodyBatteryLatest":35})
                self.assertEqual({item["reason"] for item in result["missing"]},{"upstream_204"})

        paths[summary_path] = (204,None)
        paths[f"/usersummary-service/stats/hydration/daily/{day}/{day}"] = (200,[{"valueInML":-1}])
        with mock(responses=paths) as (url, _):
            with stdio(url,GARMIN_TIMEZONE="Pacific/Kiritimati") as rpc:
                result = call(rpc,"garmin_day")
                self.assertEqual(result["status"],"no_data")
                self.assertNotIn("data",result)
                self.assertIn({"component":"hydration","reason":"empty"},result["missing"])

    def test_recovery_returns_sleep_with_explicit_missing_hrv(self):
        day = "2026-11-30"
        sleep = {"calendarDate":day,"sleepTimeSeconds":26520,"deepSleepSeconds":4800,
                 "sleepScores":{"overall":{"value":84}},"averageSpO2Value":96,
                 "sleepStartTimestampGMT":"2026-11-29 22:30:00","dailyNapDTOS":[{"napTimeSeconds":1200}]}
        with mock(responses={"/sleep-service/sleep/dailySleep":(200,sleep),
                             f"/hrv-service/hrv/{day}":(204,None),
                             "/usersummary-service/usersummary/daily":(200,{"restingHeartRate":52})}) as (url,_):
            with stdio(url) as rpc:
                result = call(rpc,"garmin_recovery",date=day,detail="full")
                self.assertEqual(result["status"],"partial")
                self.assertEqual(result["missing"],[{"component":"hrv","reason":"upstream_204"}])
                self.assertEqual(result["data"]["sleep"]["score"],84)
                self.assertEqual(result["data"]["sleep"]["start"],"2026-11-29T22:30:00Z")
                self.assertEqual(result["data"]["restingHrBpm"],52)
                self.assertEqual(result["data"]["overnightSpO2Pct"],96)

    def test_recovery_reads_epoch_sleep_times_and_nightly_averages(self):
        day = "2026-11-30"
        # Shape of a real Personal API dailySleep record: epoch milliseconds for
        # the sleep window, local times as epoch milliseconds of the wall clock.
        sleep = {"calendarDate":day,"sleepTimeSeconds":26520,"deepSleepSeconds":4800,
                 "sleepStartTimestampGMT":1795991400000,"sleepEndTimestampGMT":1796019000000,
                 "sleepStartTimestampLocal":1795995000000,"sleepEndTimestampLocal":1796022600000,
                 "autoSleepStartTimestampGMT":None,"awakeCount":2,"avgHeartRate":51.4,
                 "avgSleepStress":14.25,"averageRespirationValue":14.0,
                 "lowestRespirationValue":11.0,"highestRespirationValue":19.0,
                 "sleepScores":{"overall":{"value":84,"qualifierKey":"GOOD"},
                                "restlessness":{"qualifierKey":"EXCELLENT","optimalStart":0.0,"optimalEnd":5.0},
                                "remPercentage":{"value":22,"qualifierKey":"GOOD","optimalStart":21.0,"optimalEnd":31.0}}}
        responses = {"/sleep-service/sleep/dailySleep":(200,sleep),
                     f"/hrv-service/hrv/{day}":(200,{"hrvSummary":{"lastNightAvg":40}}),
                     "/usersummary-service/usersummary/daily":(200,{"restingHeartRate":52})}
        with mock(responses=responses) as (url,_):
            with stdio(url) as rpc:
                brief = call(rpc,"garmin_recovery",date=day)["data"]["sleep"]
                self.assertEqual(brief["awakeCount"],2)
                self.assertEqual(brief["avgHeartRateBpm"],51.4)
                self.assertEqual(brief["avgStress"],14.25)
                self.assertEqual(brief["avgRespirationPerMin"],14)
                for name in ("start","startLocal","subScores","lowestRespirationPerMin"):
                    self.assertNotIn(name,brief)
                full = call(rpc,"garmin_recovery",date=day,detail="full")["data"]["sleep"]
                self.assertEqual(full["start"],"2026-11-29T22:30:00Z")
                self.assertEqual(full["end"],"2026-11-30T06:10:00Z")
                self.assertEqual(full["startLocal"],"2026-11-29T23:30:00")
                self.assertEqual(full["endLocal"],"2026-11-30T07:10:00")
                self.assertEqual((full["lowestRespirationPerMin"],full["highestRespirationPerMin"]),(11,19))
                self.assertEqual(full["subScores"],{"restlessness":{"qualifier":"EXCELLENT"},
                                                    "remPercentage":{"qualifier":"GOOD","value":22}})
                record = call(rpc,"garmin_wellness_detail",date=day,dataset="sleep")["data"]["records"][0]
                self.assertEqual(record["sleepStartTimestampGMT"],"2026-11-29T22:30:00Z")
                self.assertEqual(record["sleepStartTimestampLocal"],"2026-11-29T23:30:00")

    def test_recovery_reports_nighttime_oxygen_saturation_independently_of_sleep(self):
        examples = [
            ("2026-11-25", (200, {"sleepTimeSeconds":26520,"averageSpO2Value":None}), {"spo2":"empty"}),
            ("2026-11-26", (200, {"sleepTimeSeconds":26520,"averageSpO2Value":101}), {"spo2":"empty"}),
            ("2026-11-27", (204, None), {"sleep":"upstream_204","spo2":"upstream_204"}),
            ("2026-11-28", (503, None), {"sleep":"error","spo2":"error"}),
            ("2026-11-29", (200, {"averageSpO2Value":96}), {"sleep":"empty"}),
        ]
        sleep_by_day = {day:reply for day,reply,_ in examples}
        paths = {
            "/sleep-service/sleep/dailySleep":lambda query:sleep_by_day[query["date"][0]],
            "/usersummary-service/usersummary/daily":(200,{"restingHeartRate":52}),
            **{f"/hrv-service/hrv/{day}":(200,{"lastNightAvg":40}) for day in sleep_by_day},
        }
        with mock(responses=paths) as (url,_):
            with stdio(url) as rpc:
                for day, (_, sleep), missing in examples:
                    with self.subTest(day=day):
                        result = call(rpc,"garmin_recovery",date=day)
                        self.assertEqual(result["status"],"partial")
                        self.assertEqual({item["component"]:item["reason"] for item in result["missing"]}, missing)
                        self.assertEqual(result["data"]["restingHrBpm"],52)
                        if "spo2" in missing:
                            self.assertNotIn("overnightSpO2Pct",result["data"])
                        else:
                            self.assertEqual(result["data"]["overnightSpO2Pct"],96)
                        if sleep and "sleepTimeSeconds" in sleep:
                            self.assertEqual(result["data"]["sleep"]["durationSec"],26520)

    def test_activity_search_pages_with_exact_ids_and_repeated_filters(self):
        path = "/activitylist-service/activities/search/activities"
        def search(query):
            self.assertEqual(query["excludeChildren"], ["true"])
            self.assertEqual(query["excludedActivitySubType"], ["trail_running", "treadmill_running"])
            start, limit = int(query["start"][0]), int(query["limit"][0])
            return 200, [{"activityId": 9007199254740993 + index, "activityName": str(index),
                          "startTimeLocal": "2026-11-28 17:10:00", "duration": 0}
                         for index in range(start, min(start + limit, 3))]
        with mock(responses={path: search}) as (url, _):
            args = {"filters": {"excludedActivitySubType": ["trail_running", "treadmill_running"]}, "pageSize": 2}
            with stdio(url) as rpc:
                first = call(rpc, "garmin_activities", **args)
                self.assertEqual(first["data"]["activities"][0],
                                 {"activityId":"9007199254740993","name":"0","startLocal":"2026-11-28T17:10:00","durationSec":0})
                second = call(rpc, "garmin_activities", cursor=first["nextCursor"], **args)
                self.assertEqual(second["data"]["activities"][0]["activityId"], "9007199254740995")
                self.assertNotIn("nextCursor", second)
                args["filters"]["search"] = "run"
                self.assertEqual(call(rpc, "garmin_activities", cursor=first["nextCursor"], **args)["code"], "invalid_cursor")

    def test_strength_filter_uses_child_key_and_explains_rejected_type(self):
        path = "/activitylist-service/activities/search/activities"
        def search(query):
            if query.get("activityType") == ["strength_training"]:
                return 400, {}
            self.assertEqual(query.get("activitySubType"), ["strength_training"])
            return 200, [{"activityId":1,"activityType":{"typeKey":"strength_training"},
                          "startTimeLocal":"2026-11-30 17:00:00"}]
        with mock(responses={path:search}) as (url,_):
            with stdio(url) as rpc:
                activities = call(rpc,"garmin_activities",filters={"activitySubType":"strength_training"})
                self.assertEqual(activities["data"]["activities"][0]["type"], "strength_training")
                args = {"metrics":["activity_count"],"startDate":"2026-11-30","endDate":"2026-11-30"}
                trends = call(rpc,"garmin_trends",**args,activitySubType="strength_training")
                self.assertEqual(trends["data"]["stats"]["activity_count"]["total"], 1)
                for error in (
                    call(rpc,"garmin_activities",filters={"activityType":"strength_training"}),
                    call(rpc,"garmin_trends",**args,activityType="strength_training"),
                ):
                    self.assertEqual(error["code"], "invalid_argument")
                    self.assertIn("parent", error["message"])
                    self.assertIn("activitySubType", error["message"])

    def test_activity_search_honors_the_payload_limit_at_record_boundaries(self):
        path = "/activitylist-service/activities/search/activities"
        activities = [{"activityId":1,"activityName":"a","description":"x"*8_500},
                      {"activityId":2,"activityName":"b","description":"y"*8_500},
                      {"activityId":3,"activityName":"c","description":"z"*17_000}]
        def search(query):
            start, limit = int(query["start"][0]), int(query["limit"][0])
            return 200, activities[start:start+limit]
        with mock(responses={path:search}) as (url,_):
            with stdio(url) as rpc:
                args = {"detail":"full"}
                first = call(rpc,"garmin_activities",**args)
                self.assertEqual(len(first["data"]["activities"]),1)
                self.assertLessEqual(len(json.dumps(first["data"],separators=(",",":"))),16*1024)
                second = call(rpc,"garmin_activities",cursor=first["nextCursor"],**args)
                self.assertEqual(second["data"]["activities"][0]["activityId"],"2")
                failure = call(rpc,"garmin_activities",cursor=second["nextCursor"],**args)
                self.assertEqual(failure["code"],"response_too_large")
                self.assertIn("summary",failure["message"])

    def test_workout_steps_are_paged_at_step_boundaries(self):
        path = "/activity-service/activity/9007199254740993/workouts"
        workouts = [{"workoutName":"Lower body", "steps":[
            {"stepIndex":1, "intensity":"ACTIVE", "exerciseName":"BARBELL_BACK_SQUAT"},
            {"stepIndex":2, "intensity":"REST", "durationType":"TIME", "durationValue":90}]}]
        with mock(responses={path:(200, workouts)}) as (url, _):
            with stdio(url) as rpc:
                args = {"activityId":"9007199254740993","view":"workout","pageSize":1}
                first = call(rpc, "garmin_activity", **args)
                self.assertEqual(first["data"]["workouts"][0]["steps"],
                                 [{"index":1,"type":"work","exercise":"barbell_back_squat"}])
                second = call(rpc, "garmin_activity", cursor=first["nextCursor"], **args)
                self.assertEqual(second["data"]["workouts"][0]["steps"],
                                 [{"index":2,"type":"rest","durationSec":90}])

    def test_cache_survives_restart_and_evicts_the_lru_at_the_hard_limit(self):
        payload = {"measurementSystem": "m" * 280}
        with tempfile.TemporaryDirectory() as scoped:
            cache = {"GARMIN_CACHE_DIR": scoped, "GARMIN_CACHE_MAX_BYTES": "850",
                     "GARMIN_CACHE_TARGET_BYTES": "660"}
            # Drive the same endpoint through three distinct normalized host scopes.
            with mock(responses={PROFILE: (200, payload)}) as (url, requests):
                for host in (url, url.replace("127.0.0.1", "localhost"), url):
                    with stdio(host, **cache) as rpc:
                        self.assertEqual(call(rpc, "garmin_reference", section="profile")["data"]["profile"], payload)
                self.assertEqual(requests[PROFILE], 2)
                self.assertEqual(requests[TOKEN_PATH], 2)
                with mock(responses={PROFILE: (200, payload)}) as (second, other):
                    with stdio(second, **cache) as rpc:
                        self.assertEqual(call(rpc, "garmin_reference", section="profile")["status"], "ok")
                    self.assertEqual(other[PROFILE], 1)
                with stdio(url, **cache) as rpc:
                    self.assertEqual(call(rpc, "garmin_reference", section="profile")["status"], "ok")
                self.assertEqual(requests[PROFILE], 2)
                with stdio(url.replace("127.0.0.1", "localhost"), **cache) as rpc:
                    self.assertEqual(call(rpc, "garmin_reference", section="profile")["status"], "ok")
                self.assertEqual(requests[PROFILE], 3)
                for entry in Path(scoped).iterdir():
                    self.assertEqual(entry.stat().st_mode & 0o077, 0)

    def test_cache_evicts_expired_before_a_fresh_older_entry(self):
        payload = {"measurementSystem": "m" * 280}
        cache = {"GARMIN_CACHE_MAX_BYTES": "850","GARMIN_CACHE_TARGET_BYTES": "660",
                 "GARMIN_CACHE_TODAY_TTL_SECONDS":"1"}
        with mock(responses={PROFILE:(200,payload)}) as (url,requests):
            with stdio(url,**cache) as rpc:
                self.assertEqual(call(rpc,"garmin_reference",section="profile")["status"],"ok")
            with stdio(url.replace("127.0.0.1","localhost"),GARMIN_CACHE_HISTORY_TTL_SECONDS="2",**cache) as rpc:
                self.assertEqual(call(rpc,"garmin_reference",section="profile")["status"],"ok")
            time.sleep(2.1)
            with mock(responses={PROFILE:(200,payload)}) as (third,_):
                with stdio(third,**cache) as rpc:
                    self.assertEqual(call(rpc,"garmin_reference",section="profile")["status"],"ok")
            with stdio(url,**cache) as rpc:
                self.assertEqual(call(rpc,"garmin_reference",section="profile")["status"],"ok")
            self.assertEqual(requests[PROFILE],2)

    def test_profile_keeps_exact_ids_and_reuses_the_exchanged_jwt(self):
        with mock(responses={PROFILE: (200, {"userId": 9007199254740993, "measurementSystem": "metric"})}) as (url, requests):
            with stdio(url) as rpc:
                self.assertEqual(rpc("server/discover")["supportedVersions"], ["2026-07-28"])
                for version in ("2025-11-25", "2025-06-18"):
                    self.assertEqual(rpc("initialize", {"protocolVersion": version})["protocolVersion"], version)
                for _ in range(2):
                    payload = call(rpc, "garmin_reference", section="profile")
                    self.assertEqual(payload["data"]["profile"]["userId"], "9007199254740993")
            self.assertEqual(requests[TOKEN_PATH], 1)

    def test_profile_204_is_explicit_and_key_rejection_is_actionable(self):
        with mock(responses={PROFILE: (204, None)}) as (url, _):
            with stdio(url) as rpc:
                self.assertEqual(call(rpc, "garmin_reference", section="profile"),
                                 {"status": "no_data", "missing": [{"component": "profile", "reason": "upstream_204"}]})
        with mock(exchange=401) as (url, _):
            with stdio(url) as rpc:
                result = rpc("tools/call", {"name": "garmin_reference", "arguments": {"section": "profile"}})
                self.assertTrue(result["isError"])
                self.assertEqual(result["structuredContent"]["code"], "key_invalid")
                self.assertIn("personalApiToken", result["structuredContent"]["message"])


if __name__ == "__main__":
    unittest.main()
