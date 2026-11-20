//! Everyday unit conversions.
//!
//! Every unit is one factor (and, for temperatures, one offset) into its
//! category's base unit, so a conversion is `(value * factor + offset)` in and
//! `(base - offset) / factor` out. The table is a curated set of units people
//! type into a launcher, not a general units library.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Category {
    Length,
    Mass,
    Temperature,
    Volume,
    Area,
    Speed,
    Time,
    Data,
    Energy,
    Power,
    Pressure,
    Angle,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Self::Length => "Length",
            Self::Mass => "Mass",
            Self::Temperature => "Temperature",
            Self::Volume => "Volume",
            Self::Area => "Area",
            Self::Speed => "Speed",
            Self::Time => "Time",
            Self::Data => "Data",
            Self::Energy => "Energy",
            Self::Power => "Power",
            Self::Pressure => "Pressure",
            Self::Angle => "Angle",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Unit {
    pub category: Category,
    /// Multiplier into the category's base unit.
    pub factor: f64,
    /// Added after the multiplier. Only temperatures need it.
    pub offset: f64,
    /// How the answer is written, e.g. `km` or `°C`.
    pub suffix: &'static str,
}

const fn linear(category: Category, factor: f64, suffix: &'static str) -> Unit {
    Unit {
        category,
        factor,
        offset: 0.0,
        suffix,
    }
}

/// Base units: metre, kilogram, degree Celsius, litre, square metre, metre per
/// second, second, byte, joule, watt, pascal, radian.
const UNITS: &[(&str, Unit)] = &[
    // Length
    ("m", linear(Category::Length, 1.0, "m")),
    ("meter", linear(Category::Length, 1.0, "m")),
    ("meters", linear(Category::Length, 1.0, "m")),
    ("metre", linear(Category::Length, 1.0, "m")),
    ("metres", linear(Category::Length, 1.0, "m")),
    ("km", linear(Category::Length, 1_000.0, "km")),
    ("kilometer", linear(Category::Length, 1_000.0, "km")),
    ("kilometers", linear(Category::Length, 1_000.0, "km")),
    ("kilometre", linear(Category::Length, 1_000.0, "km")),
    ("kilometres", linear(Category::Length, 1_000.0, "km")),
    ("cm", linear(Category::Length, 0.01, "cm")),
    ("centimeter", linear(Category::Length, 0.01, "cm")),
    ("centimeters", linear(Category::Length, 0.01, "cm")),
    ("mm", linear(Category::Length, 0.001, "mm")),
    ("millimeter", linear(Category::Length, 0.001, "mm")),
    ("millimeters", linear(Category::Length, 0.001, "mm")),
    ("um", linear(Category::Length, 1e-6, "µm")),
    ("µm", linear(Category::Length, 1e-6, "µm")),
    ("micron", linear(Category::Length, 1e-6, "µm")),
    ("mi", linear(Category::Length, 1_609.344, "mi")),
    ("mile", linear(Category::Length, 1_609.344, "mi")),
    ("miles", linear(Category::Length, 1_609.344, "mi")),
    ("yd", linear(Category::Length, 0.9144, "yd")),
    ("yard", linear(Category::Length, 0.9144, "yd")),
    ("yards", linear(Category::Length, 0.9144, "yd")),
    ("ft", linear(Category::Length, 0.3048, "ft")),
    ("foot", linear(Category::Length, 0.3048, "ft")),
    ("feet", linear(Category::Length, 0.3048, "ft")),
    ("in", linear(Category::Length, 0.0254, "in")),
    ("inch", linear(Category::Length, 0.0254, "in")),
    ("inches", linear(Category::Length, 0.0254, "in")),
    ("nmi", linear(Category::Length, 1_852.0, "nmi")),
    ("nauticalmile", linear(Category::Length, 1_852.0, "nmi")),
    // Mass
    ("kg", linear(Category::Mass, 1.0, "kg")),
    ("kilogram", linear(Category::Mass, 1.0, "kg")),
    ("kilograms", linear(Category::Mass, 1.0, "kg")),
    ("g", linear(Category::Mass, 0.001, "g")),
    ("gram", linear(Category::Mass, 0.001, "g")),
    ("grams", linear(Category::Mass, 0.001, "g")),
    ("mg", linear(Category::Mass, 1e-6, "mg")),
    ("t", linear(Category::Mass, 1_000.0, "t")),
    ("tonne", linear(Category::Mass, 1_000.0, "t")),
    ("tonnes", linear(Category::Mass, 1_000.0, "t")),
    ("lb", linear(Category::Mass, 0.453_592_37, "lb")),
    ("lbs", linear(Category::Mass, 0.453_592_37, "lb")),
    ("pound", linear(Category::Mass, 0.453_592_37, "lb")),
    ("pounds", linear(Category::Mass, 0.453_592_37, "lb")),
    ("oz", linear(Category::Mass, 0.028_349_523_125, "oz")),
    ("ounce", linear(Category::Mass, 0.028_349_523_125, "oz")),
    ("ounces", linear(Category::Mass, 0.028_349_523_125, "oz")),
    ("st", linear(Category::Mass, 6.350_293_18, "st")),
    ("stone", linear(Category::Mass, 6.350_293_18, "st")),
    // Temperature (base: degree Celsius)
    (
        "c",
        Unit {
            category: Category::Temperature,
            factor: 1.0,
            offset: 0.0,
            suffix: "°C",
        },
    ),
    (
        "°c",
        Unit {
            category: Category::Temperature,
            factor: 1.0,
            offset: 0.0,
            suffix: "°C",
        },
    ),
    (
        "celsius",
        Unit {
            category: Category::Temperature,
            factor: 1.0,
            offset: 0.0,
            suffix: "°C",
        },
    ),
    (
        "degc",
        Unit {
            category: Category::Temperature,
            factor: 1.0,
            offset: 0.0,
            suffix: "°C",
        },
    ),
    (
        "f",
        Unit {
            category: Category::Temperature,
            factor: 5.0 / 9.0,
            offset: -(32.0 * 5.0 / 9.0),
            suffix: "°F",
        },
    ),
    (
        "°f",
        Unit {
            category: Category::Temperature,
            factor: 5.0 / 9.0,
            offset: -(32.0 * 5.0 / 9.0),
            suffix: "°F",
        },
    ),
    (
        "fahrenheit",
        Unit {
            category: Category::Temperature,
            factor: 5.0 / 9.0,
            offset: -(32.0 * 5.0 / 9.0),
            suffix: "°F",
        },
    ),
    (
        "degf",
        Unit {
            category: Category::Temperature,
            factor: 5.0 / 9.0,
            offset: -(32.0 * 5.0 / 9.0),
            suffix: "°F",
        },
    ),
    (
        "k",
        Unit {
            category: Category::Temperature,
            factor: 1.0,
            offset: -273.15,
            suffix: "K",
        },
    ),
    (
        "kelvin",
        Unit {
            category: Category::Temperature,
            factor: 1.0,
            offset: -273.15,
            suffix: "K",
        },
    ),
    // Volume
    ("l", linear(Category::Volume, 1.0, "L")),
    ("liter", linear(Category::Volume, 1.0, "L")),
    ("liters", linear(Category::Volume, 1.0, "L")),
    ("litre", linear(Category::Volume, 1.0, "L")),
    ("litres", linear(Category::Volume, 1.0, "L")),
    ("ml", linear(Category::Volume, 0.001, "mL")),
    ("cl", linear(Category::Volume, 0.01, "cL")),
    ("dl", linear(Category::Volume, 0.1, "dL")),
    ("m3", linear(Category::Volume, 1_000.0, "m³")),
    ("gal", linear(Category::Volume, 3.785_411_784, "gal")),
    ("gallon", linear(Category::Volume, 3.785_411_784, "gal")),
    ("gallons", linear(Category::Volume, 3.785_411_784, "gal")),
    ("qt", linear(Category::Volume, 0.946_352_946, "qt")),
    ("quart", linear(Category::Volume, 0.946_352_946, "qt")),
    ("quarts", linear(Category::Volume, 0.946_352_946, "qt")),
    ("pt", linear(Category::Volume, 0.473_176_473, "pt")),
    ("pint", linear(Category::Volume, 0.473_176_473, "pt")),
    ("pints", linear(Category::Volume, 0.473_176_473, "pt")),
    ("cup", linear(Category::Volume, 0.236_588_236_5, "cup")),
    ("cups", linear(Category::Volume, 0.236_588_236_5, "cup")),
    (
        "floz",
        linear(Category::Volume, 0.029_573_529_562_5, "fl oz"),
    ),
    (
        "tbsp",
        linear(Category::Volume, 0.014_786_764_781_25, "tbsp"),
    ),
    ("tsp", linear(Category::Volume, 0.004_928_921_593_75, "tsp")),
    // Area
    ("m2", linear(Category::Area, 1.0, "m²")),
    ("sqm", linear(Category::Area, 1.0, "m²")),
    ("km2", linear(Category::Area, 1_000_000.0, "km²")),
    ("cm2", linear(Category::Area, 0.0001, "cm²")),
    ("ha", linear(Category::Area, 10_000.0, "ha")),
    ("hectare", linear(Category::Area, 10_000.0, "ha")),
    ("hectares", linear(Category::Area, 10_000.0, "ha")),
    ("acre", linear(Category::Area, 4_046.856_422_4, "ac")),
    ("acres", linear(Category::Area, 4_046.856_422_4, "ac")),
    ("ft2", linear(Category::Area, 0.092_903_04, "ft²")),
    ("sqft", linear(Category::Area, 0.092_903_04, "ft²")),
    ("in2", linear(Category::Area, 0.000_645_16, "in²")),
    ("sqin", linear(Category::Area, 0.000_645_16, "in²")),
    ("mi2", linear(Category::Area, 2_589_988.110_336, "mi²")),
    ("sqmi", linear(Category::Area, 2_589_988.110_336, "mi²")),
    // Speed
    ("m/s", linear(Category::Speed, 1.0, "m/s")),
    ("mps", linear(Category::Speed, 1.0, "m/s")),
    ("km/h", linear(Category::Speed, 1.0 / 3.6, "km/h")),
    ("kmh", linear(Category::Speed, 1.0 / 3.6, "km/h")),
    ("kph", linear(Category::Speed, 1.0 / 3.6, "km/h")),
    ("mph", linear(Category::Speed, 0.447_04, "mph")),
    ("mi/h", linear(Category::Speed, 0.447_04, "mph")),
    ("kn", linear(Category::Speed, 0.514_444_444_444_444_4, "kn")),
    (
        "knot",
        linear(Category::Speed, 0.514_444_444_444_444_4, "kn"),
    ),
    (
        "knots",
        linear(Category::Speed, 0.514_444_444_444_444_4, "kn"),
    ),
    // Time
    ("s", linear(Category::Time, 1.0, "s")),
    ("sec", linear(Category::Time, 1.0, "s")),
    ("secs", linear(Category::Time, 1.0, "s")),
    ("second", linear(Category::Time, 1.0, "s")),
    ("seconds", linear(Category::Time, 1.0, "s")),
    ("ms", linear(Category::Time, 0.001, "ms")),
    ("us", linear(Category::Time, 1e-6, "µs")),
    ("min", linear(Category::Time, 60.0, "min")),
    ("mins", linear(Category::Time, 60.0, "min")),
    ("minute", linear(Category::Time, 60.0, "min")),
    ("minutes", linear(Category::Time, 60.0, "min")),
    ("h", linear(Category::Time, 3_600.0, "h")),
    ("hr", linear(Category::Time, 3_600.0, "h")),
    ("hrs", linear(Category::Time, 3_600.0, "h")),
    ("hour", linear(Category::Time, 3_600.0, "h")),
    ("hours", linear(Category::Time, 3_600.0, "h")),
    ("day", linear(Category::Time, 86_400.0, "d")),
    ("days", linear(Category::Time, 86_400.0, "d")),
    ("week", linear(Category::Time, 604_800.0, "wk")),
    ("weeks", linear(Category::Time, 604_800.0, "wk")),
    // Data (base: byte). Bits are an eighth, so a lower-case `b` is a bit and
    // `byte`/`bytes` is the unambiguous spelling for a byte.
    ("b", linear(Category::Data, 0.125, "bit")),
    ("bit", linear(Category::Data, 0.125, "bit")),
    ("bits", linear(Category::Data, 0.125, "bit")),
    ("byte", linear(Category::Data, 1.0, "B")),
    ("bytes", linear(Category::Data, 1.0, "B")),
    ("kb", linear(Category::Data, 1_000.0, "kB")),
    ("mb", linear(Category::Data, 1_000_000.0, "MB")),
    ("gb", linear(Category::Data, 1_000_000_000.0, "GB")),
    ("tb", linear(Category::Data, 1e12, "TB")),
    ("kib", linear(Category::Data, 1_024.0, "KiB")),
    ("mib", linear(Category::Data, 1_048_576.0, "MiB")),
    ("gib", linear(Category::Data, 1_073_741_824.0, "GiB")),
    ("tib", linear(Category::Data, 1_099_511_627_776.0, "TiB")),
    // Energy
    ("j", linear(Category::Energy, 1.0, "J")),
    ("kj", linear(Category::Energy, 1_000.0, "kJ")),
    ("mj", linear(Category::Energy, 1_000_000.0, "MJ")),
    ("cal", linear(Category::Energy, 4.184, "cal")),
    ("kcal", linear(Category::Energy, 4_184.0, "kcal")),
    ("wh", linear(Category::Energy, 3_600.0, "Wh")),
    ("kwh", linear(Category::Energy, 3_600_000.0, "kWh")),
    // Power
    ("w", linear(Category::Power, 1.0, "W")),
    ("kw", linear(Category::Power, 1_000.0, "kW")),
    ("mw", linear(Category::Power, 1_000_000.0, "MW")),
    ("hp", linear(Category::Power, 745.699_871_582_270_2, "hp")),
    // Pressure
    ("pa", linear(Category::Pressure, 1.0, "Pa")),
    ("kpa", linear(Category::Pressure, 1_000.0, "kPa")),
    ("mpa", linear(Category::Pressure, 1_000_000.0, "MPa")),
    ("bar", linear(Category::Pressure, 100_000.0, "bar")),
    ("mbar", linear(Category::Pressure, 100.0, "mbar")),
    ("psi", linear(Category::Pressure, 6_894.757_293_168, "psi")),
    ("atm", linear(Category::Pressure, 101_325.0, "atm")),
    ("mmhg", linear(Category::Pressure, 133.322_387_415, "mmHg")),
    ("torr", linear(Category::Pressure, 133.322_368_421, "Torr")),
    // Angle
    ("rad", linear(Category::Angle, 1.0, "rad")),
    ("radian", linear(Category::Angle, 1.0, "rad")),
    ("radians", linear(Category::Angle, 1.0, "rad")),
    (
        "deg",
        linear(Category::Angle, std::f64::consts::PI / 180.0, "°"),
    ),
    (
        "degree",
        linear(Category::Angle, std::f64::consts::PI / 180.0, "°"),
    ),
    (
        "degrees",
        linear(Category::Angle, std::f64::consts::PI / 180.0, "°"),
    ),
    (
        "°",
        linear(Category::Angle, std::f64::consts::PI / 180.0, "°"),
    ),
    (
        "grad",
        linear(Category::Angle, std::f64::consts::PI / 200.0, "grad"),
    ),
    (
        "turn",
        linear(Category::Angle, std::f64::consts::TAU, "turn"),
    ),
];

/// Longest alias the table accepts, so a stray sentence is not looked up.
const MAX_ALIAS: usize = 24;

/// Resolves one written unit, ignoring case and a trailing period.
pub fn lookup(token: &str) -> Option<Unit> {
    let token = token.trim().trim_end_matches('.');
    if token.is_empty() || token.len() > MAX_ALIAS {
        return None;
    }
    // One ASCII fold, so `KM`, `Km` and `km` are the same unit. `to_lowercase`
    // also folds `°C`, which keeps a typed degree sign working.
    let folded = token.to_lowercase();
    UNITS
        .iter()
        .find(|(alias, _)| *alias == folded)
        .map(|(_, unit)| *unit)
}

/// True when the text is a unit this table knows.
pub fn is_unit(token: &str) -> bool {
    lookup(token).is_some()
}

/// Converts between two units of the same category. A cross-category request
/// has no answer, so it converts to nothing rather than to a wrong number.
pub fn convert(value: f64, from: Unit, to: Unit) -> Option<f64> {
    if from.category != to.category || !value.is_finite() {
        return None;
    }
    let base = value * from.factor + from.offset;
    let result = (base - to.offset) / to.factor;
    result.is_finite().then_some(result)
}

/// Splits `5km`, `1,000 m` or `-3.5 ft` into a value and a unit.
pub fn parse_quantity(text: &str) -> Option<(f64, Unit)> {
    let text = text.trim();
    if text.is_empty() || text.len() > 96 {
        return None;
    }
    let end = text
        .char_indices()
        .take_while(|(_, c)| c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | ','))
        .last()
        .map_or(0, |(index, c)| index + c.len_utf8());
    if end == 0 {
        return None;
    }
    let (number, unit) = text.split_at(end);
    let value = parse_number(number)?;
    let unit = lookup(unit)?;
    Some((value, unit))
}

/// Parses a number with `.` decimals and `,` grouping separators.
pub fn parse_number(text: &str) -> Option<f64> {
    let cleaned: String = text.chars().filter(|c| *c != ',' && *c != '_').collect();
    if cleaned.is_empty() {
        return None;
    }
    cleaned.parse::<f64>().ok().filter(|v| v.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(name: &str) -> Unit {
        lookup(name).unwrap_or_else(|| panic!("{name} is not a known unit"))
    }

    #[test]
    fn converts_within_a_category() {
        assert!((convert(5.0, unit("km"), unit("mi")).unwrap() - 3.106_855_961).abs() < 1e-6);
        assert!((convert(1.0, unit("mi"), unit("ft")).unwrap() - 5280.0).abs() < 1e-9);
        assert!((convert(2.0, unit("GB"), unit("MB")).unwrap() - 2000.0).abs() < 1e-9);
        assert!((convert(1.0, unit("h"), unit("min")).unwrap() - 60.0).abs() < 1e-12);
    }

    #[test]
    fn temperatures_use_affine_conversion() {
        assert!((convert(100.0, unit("c"), unit("f")).unwrap() - 212.0).abs() < 1e-9);
        assert!((convert(32.0, unit("f"), unit("c")).unwrap() - 0.0).abs() < 1e-9);
        assert!((convert(0.0, unit("c"), unit("k")).unwrap() - 273.15).abs() < 1e-9);
        assert!((convert(300.0, unit("k"), unit("c")).unwrap() - 26.85).abs() < 1e-9);
    }

    #[test]
    fn rejects_cross_category_and_unknown_units() {
        assert!(convert(1.0, unit("km"), unit("kg")).is_none());
        assert!(lookup("furlong").is_none());
        assert!(lookup("").is_none());
        assert!(lookup(&"a".repeat(MAX_ALIAS + 1)).is_none());
    }

    #[test]
    fn parses_quantities_with_and_without_a_space() {
        let (value, unit) = parse_quantity("5km").unwrap();
        assert_eq!(value, 5.0);
        assert_eq!(unit.category, Category::Length);
        let (value, unit) = parse_quantity("1,000 m").unwrap();
        assert_eq!(value, 1000.0);
        assert_eq!(unit.suffix, "m");
        let (value, _) = parse_quantity("-3.5 ft").unwrap();
        assert_eq!(value, -3.5);
        assert!(parse_quantity("km").is_none());
        assert!(parse_quantity("5").is_none());
        assert!(parse_quantity("five km").is_none());
    }

    #[test]
    fn every_alias_is_lowercase_and_unique() {
        let mut seen = std::collections::HashSet::new();
        for (alias, _) in UNITS {
            assert_eq!(*alias, alias.to_lowercase(), "{alias} must be lowercase");
            assert!(seen.insert(*alias), "{alias} is listed twice");
        }
    }
}
