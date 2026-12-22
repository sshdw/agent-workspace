"""Bounded regression checks for the P0.3 source extractor."""
import unittest

from check_route_parity import (
    HUB, builder_routes, compare, fixture_bindings, mounted_builders, openapi_operations, read_source,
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
        ))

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


if __name__ == "__main__":
    unittest.main()
