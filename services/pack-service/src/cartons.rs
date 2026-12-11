//! Cartonization: choosing the boxes an order ships in.
//!
//! First-fit decreasing: units are packed largest first, each into the first package that can
//! take it (moving that package up to a bigger carton if it has to), else into a new package in
//! the smallest carton that fits it. A carton fits a set of units when every unit fits inside it
//! in some orientation, their volume fills at most `FILL` of it (packing is never perfect), and
//! the total stays under the carton's weight limit. Units too big or heavy for any carton ship
//! in their own container ("SIOC"), one per package.
//!
//! Every box goes with Amazon Logistics. So do items in their own container that one driver
//! can carry; anything heavier than a one-person lift or longer than a metre goes to the
//! two-person large-item partner.

use common_events::Sku;
use std::collections::BTreeMap;

use common_events::packing::Carrier;

/// The share of a carton's volume items can realistically fill.
const FILL: f64 = 0.8;
/// A one-person lift.
pub const MAX_BOX_WEIGHT_G: i64 = 23_000;

pub struct Carton {
    pub code: &'static str,
    /// Inner sides, largest first.
    pub sides_mm: [i64; 3],
    pub tare_g: i64,
    pub max_weight_g: i64,
    /// Padded envelopes: no fragile items.
    pub envelope: bool,
}

impl Carton {
    fn volume(&self) -> i64 {
        self.sides_mm.iter().product()
    }
}

/// Smallest first.
pub const CARTONS: [Carton; 6] = [
    Carton {
        code: "ENV",
        sides_mm: [350, 250, 50],
        tare_g: 30,
        max_weight_g: 1_000,
        envelope: true,
    },
    Carton {
        code: "A",
        sides_mm: [250, 200, 100],
        tare_g: 150,
        max_weight_g: MAX_BOX_WEIGHT_G,
        envelope: false,
    },
    Carton {
        code: "B",
        sides_mm: [350, 250, 150],
        tare_g: 250,
        max_weight_g: MAX_BOX_WEIGHT_G,
        envelope: false,
    },
    Carton {
        code: "C",
        sides_mm: [450, 350, 250],
        tare_g: 400,
        max_weight_g: MAX_BOX_WEIGHT_G,
        envelope: false,
    },
    Carton {
        code: "D",
        sides_mm: [600, 400, 400],
        tare_g: 700,
        max_weight_g: MAX_BOX_WEIGHT_G,
        envelope: false,
    },
    Carton {
        code: "E",
        sides_mm: [700, 500, 500],
        tare_g: 1_000,
        max_weight_g: MAX_BOX_WEIGHT_G,
        envelope: false,
    },
];

pub const SIOC: &str = "SIOC";

/// One sellable unit to pack.
#[derive(Debug, Clone, Copy)]
pub struct Unit {
    pub sku: Sku,
    /// Largest first.
    pub sides_mm: [i64; 3],
    pub weight_g: i64,
    pub fragile: bool,
    pub hazmat: bool,
}

impl Unit {
    fn volume(&self) -> i64 {
        self.sides_mm.iter().product()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Planned {
    pub carton: &'static str,
    pub sides_mm: [i64; 3],
    /// Items plus packaging.
    pub weight_g: i64,
    pub items: BTreeMap<Sku, u32>,
    pub fragile: bool,
    pub hazmat: bool,
    pub carrier: Carrier,
}

/// What's in a package so far. Sides are the largest of each unit's sorted sides: every unit
/// fits a carton exactly when this does.
#[derive(Default, Clone)]
struct Load {
    max_sides: [i64; 3],
    volume: i64,
    weight_g: i64,
    fragile: bool,
    hazmat: bool,
    items: BTreeMap<Sku, u32>,
}

impl Load {
    fn with(&self, unit: &Unit) -> Load {
        let mut next = self.clone();
        for i in 0..3 {
            next.max_sides[i] = next.max_sides[i].max(unit.sides_mm[i]);
        }
        next.volume += unit.volume();
        next.weight_g += unit.weight_g;
        next.fragile |= unit.fragile;
        next.hazmat |= unit.hazmat;
        *next.items.entry(unit.sku).or_default() += 1;
        next
    }

    fn smallest_carton(&self) -> Option<&'static Carton> {
        CARTONS.iter().find(|c| {
            (0..3).all(|i| self.max_sides[i] <= c.sides_mm[i])
                && self.volume as f64 <= c.volume() as f64 * FILL
                && self.weight_g + c.tare_g <= c.max_weight_g
                && !(c.envelope && self.fragile)
        })
    }
}

/// Plan the packages for these units.
pub fn plan(mut units: Vec<Unit>) -> Vec<Planned> {
    units.sort_by(|a, b| b.volume().cmp(&a.volume()).then(a.sku.cmp(&b.sku)));
    let mut boxes: Vec<(Load, &'static Carton)> = Vec::new();
    let mut own: Vec<Planned> = Vec::new();
    for unit in units {
        let alone = Load::default().with(&unit);
        let Some(carton) = alone.smallest_carton() else {
            own.push(Planned {
                carton: SIOC,
                sides_mm: unit.sides_mm,
                weight_g: unit.weight_g,
                items: alone.items,
                fragile: unit.fragile,
                hazmat: unit.hazmat,
                carrier: if Carrier::needs_two_people(unit.sides_mm[0], unit.weight_g) {
                    Carrier::TwoPerson
                } else {
                    Carrier::Amazon
                },
            });
            continue;
        };
        let joined = boxes.iter_mut().find_map(|(load, current)| {
            let next = load.with(&unit);
            next.smallest_carton().map(|c| {
                *load = next;
                *current = c;
            })
        });
        if joined.is_none() {
            boxes.push((alone, carton));
        }
    }
    boxes
        .into_iter()
        .map(|(load, carton)| {
            let weight_g = load.weight_g + carton.tare_g;
            Planned {
                carton: carton.code,
                sides_mm: carton.sides_mm,
                weight_g,
                carrier: Carrier::Amazon,
                items: load.items,
                fragile: load.fragile,
                hazmat: load.hazmat,
            }
        })
        .chain(own)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(sku: Sku, sides: [i64; 3], weight_g: i64) -> Unit {
        Unit {
            sku,
            sides_mm: sides,
            weight_g,
            fragile: false,
            hazmat: false,
        }
    }

    #[test]
    fn a_small_light_item_goes_in_an_envelope_with_amazon() {
        let p = plan(vec![unit(Sku::example(1), [200, 150, 20], 100)]);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].carton, "ENV");
        assert_eq!(p[0].weight_g, 130);
        assert_eq!(p[0].carrier, Carrier::Amazon);
    }

    #[test]
    fn fragile_items_never_go_in_envelopes() {
        let p = plan(vec![Unit {
            fragile: true,
            ..unit(Sku::example(1), [200, 150, 20], 100)
        }]);
        assert_eq!(p[0].carton, "A");
        assert!(p[0].fragile);
    }

    #[test]
    fn items_share_a_box_that_grows_to_fit() {
        let p = plan(vec![
            unit(Sku::example(1), [300, 200, 100], 500),
            unit(Sku::example(2), [300, 200, 100], 500),
        ]);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].carton, "C");
        assert_eq!(p[0].items.len(), 2);
    }

    #[test]
    fn heavy_orders_split_at_the_lift_limit() {
        let p = plan(
            (0..30)
                .map(|_| unit(Sku::example(1), [100, 100, 100], 1_000))
                .collect(),
        );
        assert_eq!(p.len(), 2);
        assert!(p.iter().all(|b| b.weight_g <= MAX_BOX_WEIGHT_G));
        assert_eq!(p.iter().map(|b| b.items[&Sku::example(1)]).sum::<u32>(), 30);
    }

    #[test]
    fn oversized_items_ship_in_their_own_container_with_the_two_person_crew() {
        let p = plan(vec![
            unit(Sku::example(1), [1300, 570, 290], 14_000),
            unit(Sku::example(2), [200, 150, 20], 100),
        ]);
        assert_eq!(p.len(), 2);
        let sioc = p.iter().find(|b| b.carton == SIOC).unwrap();
        assert_eq!(sioc.carrier, Carrier::TwoPerson);
        assert_eq!(sioc.sides_mm, [1300, 570, 290]);
        let boxed = p.iter().find(|b| b.carton != SIOC).unwrap();
        assert_eq!(boxed.carrier, Carrier::Amazon);
    }

    #[test]
    fn a_washing_machine_needs_two_people() {
        let p = plan(vec![unit(Sku::example(1), [850, 600, 600], 70_000)]);
        assert_eq!(p[0].carton, SIOC);
        assert_eq!(p[0].carrier, Carrier::TwoPerson);
    }

    #[test]
    fn an_item_in_its_own_box_that_one_driver_can_carry_stays_with_amazon() {
        // Too big for carton E, but light and under a metre long.
        let p = plan(vec![unit(Sku::example(1), [900, 700, 300], 8_000)]);
        assert_eq!(p[0].carton, SIOC);
        assert_eq!(p[0].carrier, Carrier::Amazon);
    }
}
