import json
import unittest

from extract_swagger import VO2_PATH, extract_spec


class SwaggerExtractionTest(unittest.TestCase):
    def test_extracts_the_official_embedded_document_without_executing_javascript(self):
        spec = {
            "openapi": "3.0.1",
            "info": {"title": "Garmin Connect Personal API", "description": "Garmin's data"},
            "paths": {VO2_PATH: {"get": {}}},
        }
        encoded = json.dumps(spec).replace("'", r"\'")
        self.assertEqual(extract_spec(f"e.exports=JSON.parse('{encoded}')"), spec)
        with self.assertRaises(ValueError):
            extract_spec(f"e.exports=JSON.parse('{encoded.replace('maxmet', 'other')}')")


if __name__ == "__main__":
    unittest.main()
