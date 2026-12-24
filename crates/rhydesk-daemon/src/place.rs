//! The offline place of an address (issue #40 step 3): a database file on this
//! computer, never a request to a website, not even as a fallback.
//!
//! [`Place`] holds two readers: the user's city database, when they put one at
//! `<data dir>/ip-place.mmdb`, and the shipped DB-IP Country Lite database the
//! package build carries (CC BY 4.0, credited in the About page and
//! THIRD_PARTY.md; the repository itself carries no database file). A city
//! database answers "approximately Dublin, Ireland"; a country-only one answers
//! "approximately Ireland"; private and link-local addresses are "on your own
//! network"; the carrier-grade NAT range (100.64.0.0/10) is the mesh, "over
//! your mesh, <name>"; with no database answering, the address simply has no
//! place. IPv4 and IPv6 alike.

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use maxminddb::Reader;
use serde::Deserialize;

/// The user's city database, when they put one at `<data dir>/ip-place.mmdb`.
pub const CITY_DB_FILE: &str = "ip-place.mmdb";

/// The environment variable the package build can point at the shipped country
/// database; unset, the system path below is used when it exists.
pub const GEO_LITE_ENV: &str = "RHYDESK_GEOLITE";

/// Where the package build installs the shipped DB-IP Country Lite database.
pub const SHIPPED_GEOLITE: &str = "/usr/share/rhydesk/dbip-country-lite.mmdb";

/// The shipped database's file name, for the exe-relative lookups below.
pub const GEOLITE_FILE: &str = "dbip-country-lite.mmdb";

/// The shipped country database's path: the environment override when set, else
/// the system path when the file is there, else the database beside the
/// executable or in its `../app` (the Windows ZIP has no installer to set
/// `RHYDESK_GEOLITE`). `None` when none answers - an address without a place.
pub fn shipped_path() -> Option<PathBuf> {
    shipped_path_for(std::env::current_exe().ok())
}

/// `shipped_path` with the executable's path given, so a test can drive the
/// exe-relative lookup without moving the test binary.
fn shipped_path_for(exe: Option<PathBuf>) -> Option<PathBuf> {
    std::env::var_os(GEO_LITE_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.exists())
        .or_else(|| {
            let path = PathBuf::from(SHIPPED_GEOLITE);
            path.exists().then_some(path)
        })
        .or_else(|| exe.as_deref().and_then(exe_local_geolite))
}

/// The database beside the executable, or one directory up in `app\`: the
/// Windows ZIP ships `bin\rhydeskd.exe` and `app\dbip-country-lite.mmdb`, and
/// the ZIP carries no installer to point `RHYDESK_GEOLITE` at it.
fn exe_local_geolite(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    let beside = dir.join(GEOLITE_FILE);
    if beside.exists() {
        return Some(beside);
    }
    let in_app = dir.join("..").join("app").join(GEOLITE_FILE);
    in_app.exists().then_some(in_app)
}

/// A DB-IP record: a country in every database, a city in the city ones.
#[derive(Deserialize)]
struct GeoRecord {
    country: Option<GeoCountry>,
    city: Option<GeoCity>,
}

#[derive(Deserialize)]
struct GeoCountry {
    name: Option<String>,
}

#[derive(Deserialize)]
struct GeoCity {
    name: Option<String>,
}

/// The offline place lookup: the user's city database when present, else the
/// shipped country database, else nothing. The readers own their bytes, so a
/// missing or unreadable file simply means no place from that source.
pub struct Place {
    city: Option<Reader<Vec<u8>>>,
    country: Option<Reader<Vec<u8>>>,
}

impl Place {
    /// Open the user's city database at `data_dir/ip-place.mmdb` when it is
    /// there, and the shipped country database at `shipped` when it is. A
    /// missing or unreadable file is no place from that source, never an error.
    pub fn open(data_dir: &Path, shipped: Option<&Path>) -> Self {
        let city_path = data_dir.join(CITY_DB_FILE);
        let city = city_path
            .exists()
            .then(|| Reader::open_readfile(&city_path).ok())
            .flatten();
        let country = shipped
            .filter(|path| path.exists())
            .and_then(|path| Reader::open_readfile(path).ok());
        Self { city, country }
    }

    /// The place text for `ip` (issue #40 step 3): the user's city database
    /// first, then the shipped country one. `mesh_name` is the machine's mesh
    /// name for a peer that arrived over the mesh.
    pub fn place(&self, ip: IpAddr, mesh_name: Option<&str>) -> String {
        let mut city: Option<String> = None;
        let mut country: Option<String> = None;
        if let Some(reader) = &self.city {
            if let Some(record) = record(reader, ip) {
                city = record.city.and_then(|city| city.name);
                country = record.country.and_then(|country| country.name);
            }
        }
        if country.is_none() {
            if let Some(reader) = &self.country {
                if let Some(record) = record(reader, ip) {
                    country = record.country.and_then(|country| country.name);
                }
            }
        }
        place_text(ip, city.as_deref(), country.as_deref(), mesh_name)
    }
}

/// One record from one database, `None` on a miss or a fault.
fn record(reader: &Reader<Vec<u8>>, ip: IpAddr) -> Option<GeoRecord> {
    reader.lookup(ip).ok()?.decode::<GeoRecord>().ok().flatten()
}

/// The place text for one address, from what the databases answered (issue
/// #40 step 3). A peer the hub knows arrived over the mesh - the tailnet
/// socketpair's loopback sentinel, which is a mesh peer, not a local one - and
/// the carrier-grade NAT range (100.64.0.0/10) say "over your mesh, <name>";
/// private, loopback and link-local addresses are "on your own network"; a city
/// database gives "approximately <city>, <country>", a country-only one
/// "approximately <country>"; with nothing answering, the address has no place.
pub fn place_text(
    ip: IpAddr,
    city: Option<&str>,
    country: Option<&str>,
    mesh_name: Option<&str>,
) -> String {
    if mesh_name.is_some() || in_cgnat(ip) {
        return match mesh_name {
            Some(name) => format!("over your mesh, {name}"),
            None => "over your mesh".to_string(),
        };
    }
    if is_private_or_link_local(ip) {
        return "on your own network".to_string();
    }
    match (city, country) {
        (Some(city), Some(country)) => format!("approximately {city}, {country}"),
        (None, Some(country)) => format!("approximately {country}"),
        _ => String::new(),
    }
}

/// Whether `ip` is private (RFC 1918, IPv4; unique local, IPv6), loopback, or
/// link-local (169.254/16, fe80::/10): a peer on the user's own machine or
/// network.
fn is_private_or_link_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback() || v4.is_private() || (v4.octets()[0] == 169 && v4.octets()[1] == 254)
        }
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.is_unique_local() || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

/// Whether `ip` is in the carrier-grade NAT range 100.64.0.0/10, the range a
/// tailnet peer arrives from.
fn in_cgnat(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.octets()[0] == 100 && (64..=127).contains(&v4.octets()[1]),
        IpAddr::V6(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    /// Issue #40 step 3: private, loopback and link-local addresses, IPv4 and
    /// IPv6, are "on your own network".
    #[test]
    fn private_and_link_local_addresses_are_on_your_own_network() {
        for ip in [
            "10.0.0.1",
            "172.16.5.4",
            "192.168.1.40",
            "169.254.10.2",
            "127.0.0.1",
        ] {
            let parsed: IpAddr = ip.parse().unwrap();
            assert_eq!(place_text(parsed, None, None, None), "on your own network");
        }
        for ip in ["fc00::1", "fd12:3456::1", "fe80::1", "::1"] {
            let parsed: IpAddr = ip.parse().unwrap();
            assert_eq!(place_text(parsed, None, None, None), "on your own network");
        }
    }

    /// Issue #40 step 3: the carrier-grade NAT range is the mesh, "over your
    /// mesh, <name>"; a peer the hub knows arrived over the mesh says so even
    /// when its address is the loopback sentinel.
    #[test]
    fn the_mesh_range_and_a_mesh_peer_say_over_your_mesh() {
        let cgnat: IpAddr = "100.96.0.5".parse().unwrap();
        assert_eq!(
            place_text(cgnat, None, None, Some("Road desk")),
            "over your mesh, Road desk"
        );
        assert_eq!(place_text(cgnat, None, None, None), "over your mesh");
        // The mesh sentinel a tsnet socketpair arrives as: the hub knows it is
        // a mesh peer, so it says so.
        let sentinel: IpAddr = "127.0.0.1".parse().unwrap();
        assert_eq!(
            place_text(sentinel, None, None, Some("Road desk")),
            "over your mesh, Road desk"
        );
    }

    /// Issue #40 step 3: a city database gives "approximately Dublin, Ireland",
    /// a country-only one "approximately Ireland", and nothing answering gives
    /// an address without a place. IPv6 too.
    #[test]
    fn the_place_text_follows_what_the_database_answered() {
        let dublin: IpAddr = "81.12.4.5".parse().unwrap();
        assert_eq!(
            place_text(dublin, Some("Dublin"), Some("Ireland"), None),
            "approximately Dublin, Ireland"
        );
        assert_eq!(
            place_text(dublin, None, Some("Ireland"), None),
            "approximately Ireland"
        );
        let vienna: IpAddr = "84.113.3.2".parse().unwrap();
        assert_eq!(place_text(vienna, None, None, None), "");
        let tokyo: IpAddr = "2404:ea20:1:1::1".parse().unwrap();
        assert_eq!(
            place_text(tokyo, Some("Tokyo"), Some("Japan"), None),
            "approximately Tokyo, Japan"
        );
    }

    /// Task rk5 (b): the Windows ZIP has no installer to set RHYDESK_GEOLITE,
    /// so the daemon finds the database beside itself or one directory up in
    /// `app\` (the ZIP ships bin\rhydeskd.exe and app\dbip-country-lite.mmdb).
    #[test]
    fn the_database_beside_the_exe_and_in_app_answers() {
        let dir = testutil::temp_dir("place-exe-local");
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("rhydeskd.exe");
        std::fs::write(&exe, b"not a real exe").unwrap();
        // Nothing there yet: no exe-local answer.
        assert_eq!(exe_local_geolite(&exe), None);
        // Beside itself: the daemon's own directory answers.
        let beside = bin.join(GEOLITE_FILE);
        std::fs::write(&beside, b"x").unwrap();
        assert_eq!(exe_local_geolite(&exe).as_deref(), Some(beside.as_path()));
        std::fs::remove_file(&beside).unwrap();
        // One directory up in app\: the ZIP layout.
        let app = dir.join("app");
        std::fs::create_dir_all(&app).unwrap();
        let in_app = app.join(GEOLITE_FILE);
        std::fs::write(&in_app, b"x").unwrap();
        assert_eq!(
            exe_local_geolite(&exe).map(|path| path.canonicalize().unwrap()),
            Some(in_app.canonicalize().unwrap())
        );
        testutil::cleanup(&dir);
    }

    /// Issue #40 step 3: with no database file, the address simply has no
    /// place - never a request to a website, not even as a fallback.
    #[test]
    fn with_no_database_the_address_has_no_place() {
        let dir = testutil::temp_dir("place-empty");
        let place = Place::open(&dir, None);
        let public: IpAddr = "81.12.4.5".parse().unwrap();
        assert_eq!(place.place(public, None), "");
        // A private address needs no database at all.
        let local: IpAddr = "192.168.1.40".parse().unwrap();
        assert_eq!(place.place(local, None), "on your own network");
        testutil::cleanup(&dir);
    }
}
