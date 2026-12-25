@testable import AutoMobilePrototypeAgentCore
import XCTest

final class PrototypeMapTests: XCTestCase {
    private func bounds(_ longitudes: [Double]) throws -> PrototypeMapBounds {
        try XCTUnwrap(PrototypeMap.bounds(longitudes.map { PrototypeMapCoordinate(lat: 10, lng: $0) }))
    }

    func testPointsOnBothSidesOfTheAntimeridianFitTheShortArc() throws {
        for longitudes in [[179.0, -179], [-179, 179], [-179, 180, 179]] {
            let bounds = try bounds(longitudes)
            XCTAssertEqual(bounds.west, 179)
            XCTAssertEqual(bounds.east, 181)
        }
        // Fiji and Samoa, with New Zealand west of both.
        let pacific = try bounds([178.4, -171.8, 174.8])
        XCTAssertEqual(pacific.west, 174.8)
        XCTAssertEqual(pacific.east, 188.2, accuracy: 1e-9)
    }

    func testPointsThatDoNotCrossKeepTheirMinimumAndMaximum() throws {
        for (longitudes, west, east) in [
            ([-122.4, -122.5], -122.5, -122.4), ([5.0], 5.0, 5.0), ([-60.0, 60], -60.0, 60.0),
            // Evenly spread points have no shorter arc.
            ([-120.0, 0, 120], -120.0, 120.0),
        ] {
            let bounds = try bounds(longitudes)
            XCTAssertEqual(bounds.west, west)
            XCTAssertEqual(bounds.east, east)
        }
        XCTAssertNil(PrototypeMap.bounds([]))
    }

    func testTheVisibleSpanIsAFractionOfTheWorldThatMayCrossItsEdge() throws {
        let crossing = try bounds([179, -179]).horizontalSpan(minimumDegrees: 0.002)
        XCTAssertEqual(crossing.x, 359.0 / 360, accuracy: 1e-12)
        XCTAssertEqual(crossing.width, 2.0 / 360, accuracy: 1e-12)
        let plain = try bounds([-90, 90]).horizontalSpan(minimumDegrees: 0.002)
        XCTAssertEqual(plain.x, 0.25, accuracy: 1e-12)
        XCTAssertEqual(plain.width, 0.5, accuracy: 1e-12)
        // One point keeps a small box around it, also on the edge itself.
        let point = try bounds([-180]).horizontalSpan(minimumDegrees: 0.002)
        XCTAssertEqual(point.x, 1 - 0.001 / 360, accuracy: 1e-12)
        XCTAssertEqual(point.width, 0.002 / 360, accuracy: 1e-12)
    }

    func testAMarkerTapInARepeatedMapBindsTheRowAndTheMarker() throws {
        let spec = try decodeSpec("""
        {"id":"maps","window":{"placement":{"type":"fullscreen"}},"requires":{"platform":["map"]},
         "data":{"groups":[
           {"id":"g1","name":"North","drivers":"a"},{"id":"g2","name":"South","drivers":"b"}],
          "a":[{"id":"d1","name":"Ana","lat":1,"lng":2}],"b":[{"id":"d2","name":"Ben","lat":3,"lng":4}]},
         "root":{"type":"column","repeat":{"items":{"path":"/groups"},"as":"group","key":"id"},"children":[
           {"type":"map","style":{"height":{"dp":200}},"camera":{"lat":1,"lng":2,"zoom":3},
            "markers":{"path":"/{group.drivers}","as":"driver","id":"{driver.id}","lat":"{driver.lat}",
                       "lng":"{driver.lng}","title":"{driver.name}"},
            "onMarkerTap":[{"type":"emit","name":"tapped_{group.id}","context":{
              "group":{"item":"name"},"driver":{"value":"{driver.name}"}}}]}]}}
        """)
        let maps = nodes("map", in: spec.root)
        XCTAssertEqual(maps.count, 2)
        for (map, expected) in zip(maps, [("g1", "North", "Ana", "d1"), ("g2", "South", "Ben", "d2")]) {
            let marker = try XCTUnwrap(PrototypeMap.model(node: map, data: spec.data).markers.first)
            var session = PrototypeSession()
            session.show(spec)
            let event = try XCTUnwrap(
                session.run(PrototypeMap.markerActions(map.onMarkerTap ?? [], marker: marker)).first
            )
            XCTAssertEqual(event.name, "tapped_\(expected.0)")
            XCTAssertEqual(event.context, [
                "group": .string(expected.1), "driver": .string(expected.2), "markerId": .string(expected.3),
            ])
        }
    }
}
