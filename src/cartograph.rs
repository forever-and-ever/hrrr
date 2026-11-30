use eternalist_cartography::{Camera, Envelope, World, Zoom};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub const ENVELOPE: Envelope = match Envelope::new(1.0, 16.85) {
    Some(envelope) => envelope,
    None => unreachable!(),
};
pub const MAX_VERTICAL_WORLD_SPAN: f64 = 0.18;

pub fn default_camera() -> Camera {
    let center = World::new([0.229_166_666_666_666_67, 0.383_960_077_341_341_9]);
    Camera::new(
        center.unwrap_or(World::EQUATOR),
        Zoom::new(4.7).unwrap_or(ENVELOPE.min()),
    )
}

pub fn envelope(height: f32) -> Envelope {
    ENVELOPE.vertical_span(height, MAX_VERTICAL_WORLD_SPAN)
}

pub mod camera_wire {
    use super::*;

    #[derive(Deserialize, Serialize)]
    #[serde(default, deny_unknown_fields)]
    struct Wire {
        center_mercator: [f64; 2],
        zoom: f64,
    }

    impl Default for Wire {
        fn default() -> Self {
            let camera = default_camera();
            Self {
                center_mercator: camera.center.xy(),
                zoom: camera.zoom.get(),
            }
        }
    }

    pub fn serialize<S: Serializer>(camera: &Camera, serializer: S) -> Result<S::Ok, S::Error> {
        Wire {
            center_mercator: camera.center.xy(),
            zoom: camera.zoom.get(),
        }
        .serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Camera, D::Error> {
        let wire = Wire::deserialize(deserializer)?;
        Ok(camera_from_wire(wire.center_mercator, wire.zoom))
    }

    pub(super) fn camera_from_wire(center: [f64; 2], zoom: f64) -> Camera {
        let default = default_camera();
        let center = World::new(center).unwrap_or(default.center);
        let zoom = if zoom.is_finite() {
            Zoom::new(zoom.clamp(ENVELOPE.min().get(), ENVELOPE.max().get()))
                .unwrap_or(default.zoom)
        } else {
            default.zoom
        };
        Camera::new(center, zoom)
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum PinWire {
    Pair(World),
    Named {
        world: World,
        #[serde(rename = "name")]
        _name: Option<String>,
    },
}

pub fn deserialize_pins<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<World>, D::Error> {
    Vec::<PinWire>::deserialize(deserializer).map(|pins| {
        pins.into_iter()
            .map(|pin| match pin {
                PinWire::Pair(world) | PinWire::Named { world, .. } => world,
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use eternalist_cartography::{Frame, lon_lat};

    #[derive(Deserialize, Serialize)]
    struct PinCase {
        #[serde(deserialize_with = "deserialize_pins")]
        pins: Vec<World>,
    }

    #[test]
    fn viewport_repels_corruption() {
        assert_eq!(
            camera_wire::camera_from_wire([f64::NAN, 4.0], f64::INFINITY),
            default_camera()
        );
    }

    #[test]
    fn viewport_envelope_frames_the_conus_from_continent_to_street() {
        let [longitude, latitude] = default_camera().center.lon_lat();
        assert!((longitude + 97.5).abs() < 0.01);
        assert!((latitude - 38.5).abs() < 0.01);

        let height = 920.0;
        let view = Camera {
            zoom: envelope(height).min(),
            ..default_camera()
        };
        let half_span = f64::from(height) / view.zoom.world_points() * 0.5;
        let north = lon_lat([0.5, view.center.xy()[1] - half_span])[1];
        let south = lon_lat([0.5, view.center.xy()[1] + half_span])[1];
        assert!((half_span.mul_add(2.0, -MAX_VERTICAL_WORLD_SPAN)).abs() < 1e-12);
        assert!((58.0..62.0).contains(&north));
        assert!((5.0..15.0).contains(&south));

        let camera = Camera {
            zoom: ENVELOPE.max(),
            ..default_camera()
        };
        let frame = Frame::new(
            camera,
            egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920.0, 1080.0)),
        );
        let full_hd_span_m = frame.meters_per_point() * 1_920.0;
        assert!((1_950.0..=2_050.0).contains(&full_hd_span_m));
    }

    #[test]
    fn pins_contract_legacy_coordinates_and_named_records() -> Result<()> {
        let pair: PinCase = toml::from_str("pins = [[0.25, 0.4]]")?;
        assert_eq!(pair.pins[0].xy(), [0.25, 0.4]);

        let named: PinCase = toml::from_str(
            r#"
            [[pins]]
            world = [0.3, 0.6]
            name = "western fire line"
            "#,
        )?;
        assert_eq!(named.pins[0].xy(), [0.3, 0.6]);

        let encoded = toml::to_string(&PinCase { pins: named.pins })?;
        assert!(encoded.contains("pins = [[0.3, 0.6]]"));
        assert!(!encoded.contains("name"));
        Ok(())
    }
}
