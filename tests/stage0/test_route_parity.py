"""Bounded regression checks for the P0.3 source extractor."""
import io
import unittest
from contextlib import redirect_stdout
from unittest.mock import patch

from check_route_parity import (
    HUB, builder_routes, compare, fixture_bindings, main, mounted_builders, openapi_operations,
    read_source, report_comparison,
)


class RouteParityTests(unittest.TestCase):
    def test_chained_methods_and_method_specific_gaps(self):
        builder = '''pub fn routes() -> Router<HubState> {
    Router::new().route("/things/{id}", get(read).post(write))
}'''
        routes = builder_routes(builder, "routes", "test.rs")
        path = "/things/{id}"
        self.assertEqual(routes, {("GET", path), ("POST", path)})
        operations = {"readThing": ("GET", path), "writeThing": ("PUT", path)}
        bindings = {"fixture.read": "readThing", "fixture.write": "writeThing", "fixture.bad": "badId"}
        self.assertEqual(compare(operations, routes, bindings), (
            {"writeThing": ("PUT", path)},
            {"fixture.write": ("writeThing", ("PUT", path)), "fixture.bad": ("badId", None)},
            {("POST", path)},
        ))

    def test_undocumented_production_routes_fail_in_both_modes(self):
        operations = {"readItem": ("GET", "/items")}
        routes = {("GET", "/items"), ("POST", "/items"), ("GET", "/other")}
        for strict, status in ((False, "Baseline comparison FAIL"), (True, "Strict parity FAIL")):
            with self.subTest(strict=strict):
                output = io.StringIO()
                with patch("check_route_parity.KNOWN_MISSING", {}), redirect_stdout(output):
                    self.assertEqual(report_comparison(operations, routes, {}, strict), 1)
                lines = output.getvalue().splitlines()
                self.assertEqual(lines[:-3], [
                    "NEW undocumented production route: GET /other",
                    "NEW undocumented production route: POST /items",
                ])
                self.assertTrue(lines[-2].endswith("Undocumented production routes: 2"))
                self.assertEqual(lines[-1], status)

    def test_only_merged_builders_count(self):
        source = read_source(HUB / "main.rs")
        original = mounted_builders(source)
        self.assertIn(("task", "routes"), original)
        self.assertNotIn(("mcp", "fixture_routes"), original)
        edited = source.replace(".merge(task::routes())", "")
        self.assertEqual(
            mounted_builders(edited), [builder for builder in original if builder[0] != "task"],
        )

    def test_unrecognized_router_syntax(self):
        source = read_source(HUB / "main.rs")
        edited = source.replace(".merge(task::routes())", '.nest("/v1", task::routes())')
        with self.assertRaisesRegex(ValueError, r"unsupported syntax near .*\.nest"):
            mounted_builders(edited)
        for expression in ('route(PATH, get(read))', 'route("/test", on(OPTIONS, read))'):
            with self.subTest(expression=expression), self.assertRaisesRegex(ValueError, "unsupported"):
                builder_routes(f"pub fn routes() -> Router<HubState> {{\nRouter::new().{expression}\n}}",
                               "routes", "test.rs")

    def test_partial_binding_extraction_is_an_error(self):
        source = read_source(HUB / "mcp.rs")
        self.assertIn("aw.tasks.get", fixture_bindings(source))
        with self.assertRaisesRegex(ValueError, "unsupported syntax near"):
            fixture_bindings(source.replace('("aw.tasks.get",', '(TOOL_NAME,'))

    def test_unresolved_openapi_path_item_is_an_error(self):
        with self.assertRaisesRegex(ValueError, r"unsupported Path Item key '\$ref'"):
            openapi_operations({"paths": {"/items": {"$ref": "#/components/pathItems/Items"}}})

    def test_null_openapi_path_item_exits_unknown(self):
        output = io.StringIO()
        with (
            patch("sys.argv", ["check_route_parity.py"]),
            patch("check_route_parity.read_source", return_value="paths:\n  /items: null\n"),
            redirect_stdout(output),
        ):
            self.assertEqual(main(), 2)
        self.assertIn("UNKNOWN extraction: OpenAPI /items: expected a Path Item mapping", output.getvalue())

    def test_known_missing_operation_requires_same_method_and_path(self):
        baseline = {("readItem", "GET", "/items"): "TASK-TEST"}
        cases = (
            (("GET", "/items"), set(), 0, ("KNOWN OpenAPI GET /items (readItem) [TASK-TEST]",)),
            (("POST", "/items"), set(), 1, ("NEW OpenAPI POST /items (readItem)",)),
            (("GET", "/other"), set(), 1, ("NEW OpenAPI GET /other (readItem)",)),
            (("GET", "/items"), {("GET", "/items")}, 1, ()),
        )
        for route, mounted, expected_exit, expected_lines in cases:
            with self.subTest(route=route, mounted=mounted):
                output = io.StringIO()
                with patch("check_route_parity.KNOWN_MISSING", baseline), redirect_stdout(output):
                    self.assertEqual(report_comparison({"readItem": route}, mounted, {}, False), expected_exit)
                stale = ("STALE baseline entry: GET /items (readItem)",) if expected_exit else ()
                self.assertEqual(output.getvalue().splitlines()[:-3], [*expected_lines, *stale])


if __name__ == "__main__":
    unittest.main()
