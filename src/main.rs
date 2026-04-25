use eframe::egui;
use lopdf::Document;
use rfd::FileDialog;
use std::collections::{HashMap, HashSet};
use std::path::Path;

// ── Geometry ──────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct Segment {
    id: usize,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    layer: Option<String>,
}

impl Segment {
    fn new(id: usize, x1: f64, y1: f64, x2: f64, y2: f64) -> Self {
        Self {
            id,
            x1,
            y1,
            x2,
            y2,
            layer: None,
        }
    }
    fn length_pts(&self) -> f64 {
        ((self.x2 - self.x1).powi(2) + (self.y2 - self.y1).powi(2)).sqrt()
    }
}

#[derive(Debug, Clone)]
struct Rect {
    id: usize,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    layer: Option<String>,
}

impl Rect {
    fn area_pts2(&self) -> f64 {
        self.w.abs() * self.h.abs()
    }
    fn perimeter_pts(&self) -> f64 {
        2.0 * (self.w.abs() + self.h.abs())
    }
}

#[derive(Debug, Clone)]
struct Polygon {
    id: usize,
    points: Vec<(f64, f64)>,
    layer: Option<String>,
}

impl Polygon {
    fn area_pts2(&self) -> f64 {
        let n = self.points.len();
        if n < 3 {
            return 0.0;
        }
        let mut area = 0f64;
        for i in 0..n {
            let (x1, y1) = self.points[i];
            let (x2, y2) = self.points[(i + 1) % n];
            area += x1 * y2 - x2 * y1;
        }
        (area / 2.0).abs()
    }
    fn perimeter_pts(&self) -> f64 {
        let n = self.points.len();
        if n < 2 {
            return 0.0;
        }
        let mut total = 0f64;
        for i in 0..n {
            let (x1, y1) = self.points[i];
            let (x2, y2) = self.points[(i + 1) % n];
            total += ((x2 - x1).powi(2) + (y2 - y1).powi(2)).sqrt();
        }
        total
    }
}

#[derive(Default, Clone)]
struct GeoData {
    segments: Vec<Segment>,
    rects: Vec<Rect>,
    polygons: Vec<Polygon>,
}

// ── OCG / Layer helpers ───────────────────────────────────────────────────────

/// Extract all Optional Content Group names from the PDF catalog.
fn extract_all_layers(doc: &Document) -> Vec<String> {
    let mut layers = Vec::new();

    // Get catalog object id
    let catalog_id = match doc.trailer.get(b"Root") {
        Ok(lopdf::Object::Reference(id)) => *id,
        _ => return layers,
    };

    // Get OCProperties reference from catalog
    let oc_ref: Option<lopdf::ObjectId> = {
        match doc.get_object(catalog_id) {
            Ok(lopdf::Object::Dictionary(cat)) => match cat.get(b"OCProperties") {
                Ok(lopdf::Object::Reference(id)) => Some(*id),
                _ => None,
            },
            _ => return layers,
        }
    };
    let oc_ref = match oc_ref {
        Some(r) => r,
        None => return layers,
    };

    // Get OCGs array from OCProperties
    let ocg_ids: Vec<lopdf::ObjectId> = {
        match doc.get_object(oc_ref) {
            Ok(lopdf::Object::Dictionary(ocp)) => match ocp.get(b"OCGs") {
                Ok(lopdf::Object::Array(arr)) => arr
                    .iter()
                    .filter_map(|o| {
                        if let lopdf::Object::Reference(id) = o {
                            Some(*id)
                        } else {
                            None
                        }
                    })
                    .collect(),
                _ => return layers,
            },
            _ => return layers,
        }
    };

    // Get name string from each OCG
    for ocg_id in ocg_ids {
        if let Ok(lopdf::Object::Dictionary(ocg)) = doc.get_object(ocg_id) {
            if let Ok(lopdf::Object::String(name_bytes, _)) = ocg.get(b"Name") {
                layers.push(String::from_utf8_lossy(name_bytes).to_string());
            }
        }
    }
    layers
}

/// Build a map from content-stream property key (e.g. b"MC0") → OCG name for a given page.
fn build_prop_map(doc: &Document, page_id: lopdf::ObjectId) -> HashMap<Vec<u8>, String> {
    let mut map = HashMap::new();

    // Get Resources — may be a reference or inline dict
    let res_ref: Option<lopdf::ObjectId> = {
        match doc.get_object(page_id) {
            Ok(lopdf::Object::Dictionary(pd)) => match pd.get(b"Resources") {
                Ok(lopdf::Object::Reference(id)) => Some(*id),
                _ => None, // inline or missing
            },
            _ => return map,
        }
    };

    // Collect (key, ocg_ref) pairs from Resources/Properties
    let entries: Vec<(Vec<u8>, lopdf::ObjectId)> = {
        let collect_from = |res: &lopdf::Dictionary| -> Vec<(Vec<u8>, lopdf::ObjectId)> {
            match res.get(b"Properties") {
                Ok(lopdf::Object::Dictionary(props)) => props
                    .iter()
                    .filter_map(|(k, v)| {
                        if let lopdf::Object::Reference(id) = v {
                            Some((k.clone(), *id))
                        } else {
                            None
                        }
                    })
                    .collect(),
                _ => vec![],
            }
        };
        if let Some(rid) = res_ref {
            match doc.get_object(rid) {
                Ok(lopdf::Object::Dictionary(res)) => collect_from(res),
                _ => return map,
            }
        } else {
            // Resources inline in page dict
            match doc.get_object(page_id) {
                Ok(lopdf::Object::Dictionary(pd)) => match pd.get(b"Resources") {
                    Ok(lopdf::Object::Dictionary(res)) => collect_from(res),
                    _ => return map,
                },
                _ => return map,
            }
        }
    };

    // Resolve each entry to an OCG name
    for (key, ocg_id) in entries {
        if let Ok(lopdf::Object::Dictionary(ocg)) = doc.get_object(ocg_id) {
            if let Ok(lopdf::Object::String(name_bytes, _)) = ocg.get(b"Name") {
                map.insert(key, String::from_utf8_lossy(name_bytes).to_string());
            }
        }
    }
    map
}

// ── PDF parsing ───────────────────────────────────────────────────────────────

fn as_f64(obj: &lopdf::Object) -> f64 {
    match obj {
        lopdf::Object::Integer(i) => *i as f64,
        lopdf::Object::Real(r) => *r as f64,
        _ => 0.0,
    }
}

// ── Symbol detection ──────────────────────────────────────────────────────────

#[derive(Clone)]
struct SymbolOccurrence {
    /// PDF resource key (e.g. "Fm3")
    key: String,
    /// Optional human-readable name from the XObject /Name entry
    display: String,
    /// Positions in PDF user-space (translation component of CTM at each Do)
    positions: Vec<(f64, f64)>,
}

fn concat_matrix(m1: [f64; 6], m2: [f64; 6]) -> [f64; 6] {
    let [a1, b1, c1, d1, e1, f1] = m1;
    let [a2, b2, c2, d2, e2, f2] = m2;
    [
        a1 * a2 + b1 * c2,
        a1 * b2 + b1 * d2,
        c1 * a2 + d1 * c2,
        c1 * b2 + d1 * d2,
        e1 * a2 + f1 * c2 + e2,
        e1 * b2 + f1 * d2 + f2,
    ]
}

fn extract_symbols(doc: &Document, page_num: u32) -> Vec<SymbolOccurrence> {
    let page_id = match doc.page_iter().nth((page_num - 1) as usize) {
        Some(id) => id,
        None => return vec![],
    };

    // Build a map: resource key → (subtype, optional display name)
    let xobj_info: HashMap<String, (String, String)> = {
        let mut info = HashMap::new();

        // Helper: get Resources dictionary (handles inline or reference)
        let res_dict_opt: Option<lopdf::Dictionary> = match doc.get_object(page_id) {
            Ok(lopdf::Object::Dictionary(pd)) => match pd.get(b"Resources") {
                Ok(lopdf::Object::Reference(id)) => match doc.get_object(*id) {
                    Ok(lopdf::Object::Dictionary(d)) => Some(d.clone()),
                    _ => None,
                },
                Ok(lopdf::Object::Dictionary(d)) => Some(d.clone()),
                _ => None,
            },
            _ => None,
        };

        if let Some(res) = res_dict_opt {
            let xobj_dict_opt: Option<lopdf::Dictionary> = match res.get(b"XObject") {
                Ok(lopdf::Object::Dictionary(d)) => Some(d.clone()),
                Ok(lopdf::Object::Reference(id)) => match doc.get_object(*id) {
                    Ok(lopdf::Object::Dictionary(d)) => Some(d.clone()),
                    _ => None,
                },
                _ => None,
            };
            if let Some(xobj_dict) = xobj_dict_opt {
                for (key_bytes, val) in &xobj_dict {
                    let key = String::from_utf8_lossy(key_bytes).to_string();
                    let obj_id = match val {
                        lopdf::Object::Reference(id) => *id,
                        _ => continue,
                    };
                    if let Ok(lopdf::Object::Stream(stream)) = doc.get_object(obj_id) {
                        let subtype = match stream.dict.get(b"Subtype") {
                            Ok(lopdf::Object::Name(n)) => String::from_utf8_lossy(n).to_string(),
                            _ => continue,
                        };
                        let display = match stream.dict.get(b"Name") {
                            Ok(lopdf::Object::Name(n)) => String::from_utf8_lossy(n).to_string(),
                            Ok(lopdf::Object::String(s, _)) => {
                                String::from_utf8_lossy(s).to_string()
                            }
                            _ => key.clone(),
                        };
                        info.insert(key, (subtype, display));
                    }
                }
            }
        }
        info
    };

    // Walk the page content stream, track CTM, collect Do invocations
    let content = match doc.get_and_decode_page_content(page_id) {
        Ok(c) => c,
        Err(_) => return vec![],
    };

    let identity = [1.0f64, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut ctm_stack: Vec<[f64; 6]> = vec![identity];
    let mut hits: HashMap<String, Vec<(f64, f64)>> = HashMap::new();

    for op in &content.operations {
        match op.operator.as_str() {
            "q" => {
                let top = ctm_stack.last().copied().unwrap_or(identity);
                ctm_stack.push(top);
            }
            "Q" => {
                if ctm_stack.len() > 1 {
                    ctm_stack.pop();
                }
            }
            "cm" => {
                if op.operands.len() >= 6 {
                    let m = [
                        as_f64(&op.operands[0]),
                        as_f64(&op.operands[1]),
                        as_f64(&op.operands[2]),
                        as_f64(&op.operands[3]),
                        as_f64(&op.operands[4]),
                        as_f64(&op.operands[5]),
                    ];
                    if let Some(top) = ctm_stack.last_mut() {
                        *top = concat_matrix(*top, m);
                    }
                }
            }
            "Do" => {
                if let Some(lopdf::Object::Name(name_bytes)) = op.operands.first() {
                    let key = String::from_utf8_lossy(name_bytes).to_string();
                    if xobj_info
                        .get(&key)
                        .map(|(t, _)| t == "Form")
                        .unwrap_or(false)
                    {
                        let ctm = ctm_stack.last().copied().unwrap_or(identity);
                        hits.entry(key).or_default().push((ctm[4], ctm[5]));
                    }
                }
            }
            _ => {}
        }
    }

    let mut result: Vec<SymbolOccurrence> = hits
        .into_iter()
        .map(|(key, positions)| {
            let display = xobj_info
                .get(&key)
                .map(|(_, d)| d.clone())
                .unwrap_or_else(|| key.clone());
            SymbolOccurrence {
                key,
                display,
                positions,
            }
        })
        .collect();
    result.sort_by(|a, b| a.display.cmp(&b.display));
    result
}

/// A symbol found by the user selecting one instance and running "Find Symbol".
#[derive(Clone)]
struct UserSymbol {
    name: String,
    positions: Vec<(f64, f64)>, // centroid of each matched instance (includes the template)
}

/// Search the full page geometry for groups of segments that match the selected template.
/// Matching is translation-only (same relative midpoints and lengths within `TOL` PDF points).
fn find_symbol_instances(geo: &GeoData, template_ids: &HashSet<usize>) -> Vec<(f64, f64)> {
    const TOL: f64 = 1.5; // PDF points

    let tmpl: Vec<&Segment> = geo
        .segments
        .iter()
        .filter(|s| template_ids.contains(&s.id))
        .collect();

    if tmpl.is_empty() {
        return vec![];
    }

    let n = tmpl.len() as f64;
    let cx = tmpl.iter().map(|s| (s.x1 + s.x2) / 2.0).sum::<f64>() / n;
    let cy = tmpl.iter().map(|s| (s.y1 + s.y2) / 2.0).sum::<f64>() / n;

    // Template: relative midpoint (dx, dy) and length for each segment
    let tmpl_rel: Vec<(f64, f64, f64)> = tmpl
        .iter()
        .map(|s| {
            let mx = (s.x1 + s.x2) / 2.0 - cx;
            let my = (s.y1 + s.y2) / 2.0 - cy;
            let len = ((s.x2 - s.x1).powi(2) + (s.y2 - s.y1).powi(2)).sqrt();
            (mx, my, len)
        })
        .collect();

    // Pre-compute midpoint and length for every segment in the page
    let seg_data: Vec<(f64, f64, f64)> = geo
        .segments
        .iter()
        .map(|s| {
            let mx = (s.x1 + s.x2) / 2.0;
            let my = (s.y1 + s.y2) / 2.0;
            let len = ((s.x2 - s.x1).powi(2) + (s.y2 - s.y1).powi(2)).sqrt();
            (mx, my, len)
        })
        .collect();

    // Spatial hash: quantised midpoint → Vec of segment indices (non-template only)
    let q = |v: f64| -> i64 { (v / TOL).round() as i64 };
    let mut mid_hash: HashMap<(i64, i64), Vec<usize>> = HashMap::new();
    for (i, &(mx, my, _)) in seg_data.iter().enumerate() {
        if !template_ids.contains(&geo.segments[i].id) {
            mid_hash.entry((q(mx), q(my))).or_default().push(i);
        }
    }

    let (amx, amy, alen) = tmpl_rel[0]; // anchor (first template segment)

    let mut positions = vec![(cx, cy)]; // template itself counts as instance 1
    let mut used: HashSet<usize> = HashSet::new();

    for (ci, &(cmx, cmy, clen)) in seg_data.iter().enumerate() {
        if template_ids.contains(&geo.segments[ci].id) || used.contains(&ci) {
            continue;
        }
        if (clen - alen).abs() > TOL {
            continue;
        }

        // Translation that maps the template anchor midpoint to this candidate
        let tx = cmx - (cx + amx);
        let ty = cmy - (cy + amy);
        let inst_cx = cx + tx;
        let inst_cy = cy + ty;

        let mut matched: HashSet<usize> = HashSet::from([ci]);
        let mut all_found = true;

        for &(rmx, rmy, rlen) in &tmpl_rel[1..] {
            let exp_mx = inst_cx + rmx;
            let exp_my = inst_cy + rmy;
            let mut found_idx: Option<usize> = None;

            'find: for dqx in -1i64..=1 {
                for dqy in -1i64..=1 {
                    if let Some(cands) = mid_hash.get(&(q(exp_mx) + dqx, q(exp_my) + dqy)) {
                        for &idx in cands {
                            if matched.contains(&idx) || used.contains(&idx) {
                                continue;
                            }
                            let (smx, smy, slen) = seg_data[idx];
                            if (slen - rlen).abs() <= TOL
                                && (smx - exp_mx).abs() <= TOL
                                && (smy - exp_my).abs() <= TOL
                            {
                                found_idx = Some(idx);
                                break 'find;
                            }
                        }
                    }
                }
            }

            if let Some(idx) = found_idx {
                matched.insert(idx);
            } else {
                all_found = false;
                break;
            }
        }

        if all_found && matched.len() == tmpl.len() {
            positions.push((inst_cx, inst_cy));
            used.extend(matched);
        }
    }

    positions
}

// ── CTM helpers ───────────────────────────────────────────────────────────────

type Ctm = [f64; 6]; // [a, b, c, d, e, f]

fn identity_ctm() -> Ctm {
    [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]
}

// PDF pre-multiplies: new_ctm = m × current.  In row-vector convention
// (PDF uses [x y 1] × M) that means we apply m first, then current.
fn concat_ctm(m: Ctm, cur: Ctm) -> Ctm {
    let [a1, b1, c1, d1, e1, f1] = m;
    let [a2, b2, c2, d2, e2, f2] = cur;
    [
        a1 * a2 + b1 * c2,
        a1 * b2 + b1 * d2,
        c1 * a2 + d1 * c2,
        c1 * b2 + d1 * d2,
        e1 * a2 + f1 * c2 + e2,
        e1 * b2 + f1 * d2 + f2,
    ]
}

fn apply_ctm(ctm: &Ctm, x: f64, y: f64) -> (f64, f64) {
    let [a, b, c, d, e, f] = *ctm;
    (a * x + c * y + e, b * x + d * y + f)
}

struct Extractor {
    segments: Vec<Segment>,
    rects: Vec<Rect>,
    polygons: Vec<Polygon>,
    next_id: usize,
    cur_x: f64,
    cur_y: f64,
    path: Vec<(f64, f64)>,
    path_closed: bool,
    prop_map: HashMap<Vec<u8>, String>,
    layer_stack: Vec<Option<String>>,
    ctm: Ctm,
    ctm_stack: Vec<Ctm>,
}

impl Extractor {
    fn new(prop_map: HashMap<Vec<u8>, String>) -> Self {
        Self {
            segments: vec![],
            rects: vec![],
            polygons: vec![],
            next_id: 1,
            cur_x: 0.0,
            cur_y: 0.0,
            path: vec![],
            path_closed: false,
            prop_map,
            layer_stack: vec![],
            ctm: identity_ctm(),
            ctm_stack: vec![],
        }
    }

    fn current_layer(&self) -> Option<String> {
        self.layer_stack.iter().rev().find_map(|l| l.clone())
    }

    fn flush_path(&mut self) {
        let layer = self.current_layer();
        if self.path.len() == 2 {
            let (x1, y1) = self.path[0];
            let (x2, y2) = self.path[1];
            let mut seg = Segment::new(self.next_id, x1, y1, x2, y2);
            seg.layer = layer;
            if seg.length_pts() > 0.5 {
                self.segments.push(seg);
                self.next_id += 1;
            }
        } else if self.path_closed && self.path.len() >= 3 {
            let poly = Polygon {
                id: self.next_id,
                points: self.path.clone(),
                layer,
            };
            if poly.area_pts2() > 1.0 {
                self.polygons.push(poly);
                self.next_id += 1;
            }
        } else {
            for pair in self.path.windows(2) {
                let mut seg =
                    Segment::new(self.next_id, pair[0].0, pair[0].1, pair[1].0, pair[1].1);
                seg.layer = layer.clone();
                if seg.length_pts() > 0.5 {
                    self.segments.push(seg);
                    self.next_id += 1;
                }
            }
        }
        self.path.clear();
        self.path_closed = false;
    }

    fn process(&mut self, ops: &[lopdf::content::Operation]) {
        for op in ops {
            match op.operator.as_str() {
                "q" => {
                    self.ctm_stack.push(self.ctm);
                }
                "Q" => {
                    if let Some(saved) = self.ctm_stack.pop() {
                        self.ctm = saved;
                    }
                }
                "cm" => {
                    if op.operands.len() >= 6 {
                        let m = [
                            as_f64(&op.operands[0]),
                            as_f64(&op.operands[1]),
                            as_f64(&op.operands[2]),
                            as_f64(&op.operands[3]),
                            as_f64(&op.operands[4]),
                            as_f64(&op.operands[5]),
                        ];
                        self.ctm = concat_ctm(m, self.ctm);
                    }
                }
                "BMC" => {
                    self.layer_stack.push(None);
                }
                "BDC" => {
                    let layer = if let (
                        Some(lopdf::Object::Name(tag)),
                        Some(lopdf::Object::Name(prop_key)),
                    ) = (op.operands.get(0), op.operands.get(1))
                    {
                        if tag == b"OC" {
                            self.prop_map.get(prop_key.as_slice()).cloned()
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    self.layer_stack.push(layer);
                }
                "EMC" => {
                    self.layer_stack.pop();
                }
                "m" => {
                    self.flush_path();
                    if let (Some(x), Some(y)) = (op.operands.first(), op.operands.get(1)) {
                        let (tx, ty) = apply_ctm(&self.ctm, as_f64(x), as_f64(y));
                        self.cur_x = tx;
                        self.cur_y = ty;
                        self.path.push((self.cur_x, self.cur_y));
                    }
                }
                "l" => {
                    if let (Some(x), Some(y)) = (op.operands.first(), op.operands.get(1)) {
                        let (tx, ty) = apply_ctm(&self.ctm, as_f64(x), as_f64(y));
                        self.cur_x = tx;
                        self.cur_y = ty;
                        self.path.push((self.cur_x, self.cur_y));
                    }
                }
                "h" => {
                    self.path_closed = true;
                }
                // Cubic Bezier: x1 y1 x2 y2 x3 y3 — endpoint is (x3,y3)
                "c" => {
                    if op.operands.len() >= 6 {
                        let (tx, ty) =
                            apply_ctm(&self.ctm, as_f64(&op.operands[4]), as_f64(&op.operands[5]));
                        self.cur_x = tx;
                        self.cur_y = ty;
                        self.path.push((tx, ty));
                    }
                }
                // Cubic Bezier, first control = current point: x2 y2 x3 y3
                "v" => {
                    if op.operands.len() >= 4 {
                        let (tx, ty) =
                            apply_ctm(&self.ctm, as_f64(&op.operands[2]), as_f64(&op.operands[3]));
                        self.cur_x = tx;
                        self.cur_y = ty;
                        self.path.push((tx, ty));
                    }
                }
                // Cubic Bezier, last control = endpoint: x1 y1 x3 y3
                "y" => {
                    if op.operands.len() >= 4 {
                        let (tx, ty) =
                            apply_ctm(&self.ctm, as_f64(&op.operands[2]), as_f64(&op.operands[3]));
                        self.cur_x = tx;
                        self.cur_y = ty;
                        self.path.push((tx, ty));
                    }
                }
                "re" => {
                    self.flush_path();
                    if op.operands.len() >= 4 {
                        let x = as_f64(&op.operands[0]);
                        let y = as_f64(&op.operands[1]);
                        let w = as_f64(&op.operands[2]);
                        let h = as_f64(&op.operands[3]);
                        let layer = self.current_layer();
                        // Transform all four corners to handle non-trivial CTMs
                        let (x0, y0) = apply_ctm(&self.ctm, x, y);
                        let (x1, y1) = apply_ctm(&self.ctm, x + w, y);
                        let (x2, y2) = apply_ctm(&self.ctm, x + w, y + h);
                        let (x3, y3) = apply_ctm(&self.ctm, x, y + h);
                        let [_a, b, c, _d, _e, _f] = self.ctm;
                        if b.abs() < 1e-9 && c.abs() < 1e-9 {
                            // Axis-aligned: store as Rect
                            let min_x = x0.min(x2);
                            let min_y = y0.min(y2);
                            self.rects.push(Rect {
                                id: self.next_id,
                                x: min_x,
                                y: min_y,
                                w: (x0 - x2).abs(),
                                h: (y0 - y2).abs(),
                                layer,
                            });
                        } else {
                            // Rotated: store as Polygon
                            self.polygons.push(Polygon {
                                id: self.next_id,
                                points: vec![(x0, y0), (x1, y1), (x2, y2), (x3, y3)],
                                layer,
                            });
                        }
                        self.next_id += 1;
                    }
                }
                "S" | "s" | "F" | "f" | "B" | "b" | "f*" | "B*" | "b*" | "n" => {
                    if matches!(op.operator.as_str(), "s" | "b" | "b*") {
                        self.path_closed = true;
                    }
                    self.flush_path();
                }
                _ => {}
            }
        }
        self.flush_path();
    }
}

fn extract_geometry(doc: &Document, page_num: u32) -> GeoData {
    let page_id = match doc.page_iter().nth((page_num - 1) as usize) {
        Some(id) => id,
        None => return GeoData::default(),
    };
    let prop_map = build_prop_map(doc, page_id);
    let mut ext = Extractor::new(prop_map);
    let content = match doc.get_and_decode_page_content(page_id) {
        Ok(c) => c,
        Err(_) => return GeoData::default(),
    };
    ext.process(&content.operations);
    let mut geo = GeoData {
        segments: ext.segments,
        rects: ext.rects,
        polygons: ext.polygons,
    };
    // Apply /Rotate so coordinates match pdfium's rendered orientation
    let rotate = get_page_rotation(doc, page_num);
    if rotate != 0 {
        // Raw MediaBox gives the pre-rotation content dimensions
        let raw = doc
            .page_iter()
            .nth((page_num - 1) as usize)
            .and_then(|id| find_media_box(doc, id))
            .unwrap_or([595.0, 842.0]);
        apply_rotation_to_geo(&mut geo, rotate, raw[0] as f64, raw[1] as f64);
    }
    geo
}

/// Walk the page-tree upward until a MediaBox is found (handles inherited values).
fn find_media_box(doc: &Document, obj_id: lopdf::ObjectId) -> Option<[f32; 2]> {
    let dict = match doc.get_object(obj_id) {
        Ok(lopdf::Object::Dictionary(d)) => d.clone(),
        _ => return None,
    };
    // Check this node first
    if let Ok(lopdf::Object::Array(arr)) = dict.get(b"MediaBox") {
        if arr.len() >= 4 {
            let w = (as_f64(&arr[2]) - as_f64(&arr[0])).abs() as f32;
            let h = (as_f64(&arr[3]) - as_f64(&arr[1])).abs() as f32;
            if w > 0.0 && h > 0.0 {
                return Some([w, h]);
            }
        }
    }
    // Recurse to parent
    if let Ok(lopdf::Object::Reference(parent_id)) = dict.get(b"Parent") {
        return find_media_box(doc, *parent_id);
    }
    None
}

/// Walk the page-tree upward to find /Rotate (inherited).  Returns 0, 90, 180 or 270.
fn find_page_rotation(doc: &Document, obj_id: lopdf::ObjectId) -> i32 {
    let dict = match doc.get_object(obj_id) {
        Ok(lopdf::Object::Dictionary(d)) => d.clone(),
        _ => return 0,
    };
    if let Ok(obj) = dict.get(b"Rotate") {
        let v = match obj {
            lopdf::Object::Integer(n) => *n as i32,
            lopdf::Object::Real(f) => *f as i32,
            _ => 0,
        };
        return ((v % 360) + 360) % 360;
    }
    if let Ok(lopdf::Object::Reference(parent_id)) = dict.get(b"Parent") {
        return find_page_rotation(doc, *parent_id);
    }
    0
}

fn get_page_rotation(doc: &Document, page_num: u32) -> i32 {
    doc.page_iter()
        .nth((page_num - 1) as usize)
        .map(|id| find_page_rotation(doc, id))
        .unwrap_or(0)
}

/// Transform content-space (x, y) into the rotated display space.
/// `cw` / `ch` are the content (MediaBox) width and height before rotation.
fn rotate_content(x: f64, y: f64, cw: f64, ch: f64, rotate: i32) -> (f64, f64) {
    match rotate {
        90 => (y, cw - x),
        180 => (cw - x, ch - y),
        270 => (ch - y, x),
        _ => (x, y),
    }
}

fn apply_rotation_to_geo(geo: &mut GeoData, rotate: i32, cw: f64, ch: f64) {
    if rotate == 0 {
        return;
    }
    for s in &mut geo.segments {
        let (x1, y1) = rotate_content(s.x1, s.y1, cw, ch, rotate);
        let (x2, y2) = rotate_content(s.x2, s.y2, cw, ch, rotate);
        s.x1 = x1;
        s.y1 = y1;
        s.x2 = x2;
        s.y2 = y2;
    }
    for r in &mut geo.rects {
        let corners = [
            rotate_content(r.x, r.y, cw, ch, rotate),
            rotate_content(r.x + r.w, r.y, cw, ch, rotate),
            rotate_content(r.x + r.w, r.y + r.h, cw, ch, rotate),
            rotate_content(r.x, r.y + r.h, cw, ch, rotate),
        ];
        let min_x = corners
            .iter()
            .map(|(x, _)| *x)
            .fold(f64::INFINITY, f64::min);
        let min_y = corners
            .iter()
            .map(|(_, y)| *y)
            .fold(f64::INFINITY, f64::min);
        let max_x = corners
            .iter()
            .map(|(x, _)| *x)
            .fold(f64::NEG_INFINITY, f64::max);
        let max_y = corners
            .iter()
            .map(|(_, y)| *y)
            .fold(f64::NEG_INFINITY, f64::max);
        r.x = min_x;
        r.y = min_y;
        r.w = max_x - min_x;
        r.h = max_y - min_y;
    }
    for p in &mut geo.polygons {
        p.points = p
            .points
            .iter()
            .map(|(x, y)| rotate_content(*x, *y, cw, ch, rotate))
            .collect();
    }
}

fn get_page_size_pts(doc: &Document, page_num: u32) -> [f32; 2] {
    let raw = doc
        .page_iter()
        .nth((page_num - 1) as usize)
        .and_then(|id| find_media_box(doc, id))
        .unwrap_or([595.0, 842.0]);
    // Swap W/H so the initial size matches pdfium's display dimensions
    match get_page_rotation(doc, page_num) {
        90 | 270 => [raw[1], raw[0]],
        _ => raw,
    }
}

// ── PDF rendering (pdfium) ────────────────────────────────────────────────────

fn try_render_page(path: &str, page_idx: u16) -> Result<(egui::ColorImage, [f32; 2]), String> {
    use pdfium_render::prelude::*;
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let lib_name = Pdfium::pdfium_platform_library_name_at_path(exe_dir.to_str().unwrap_or("."));
    let bindings = Pdfium::bind_to_library(lib_name)
        .or_else(|_| Pdfium::bind_to_library(Pdfium::pdfium_platform_library_name_at_path(".")))
        .map_err(|e| {
            format!("pdfium.dll not found — place it next to take-off.exe  (detail: {e})")
        })?;
    let pdfium = Pdfium::new(bindings);
    let doc = pdfium
        .load_pdf_from_file(path, None)
        .map_err(|e| format!("PDF load failed: {e}"))?;
    let page = doc
        .pages()
        .get(page_idx)
        .map_err(|e| format!("Page error: {e}"))?;
    let page_size = [page.width().value, page.height().value];
    let config = PdfRenderConfig::new()
        .set_target_width(1800)
        .set_maximum_height(1800);
    let image = page
        .render_with_config(&config)
        .map_err(|e| format!("Render error: {e}"))?
        .as_image()
        .into_rgba8();
    let (w, h) = (image.width() as usize, image.height() as usize);
    Ok((
        egui::ColorImage::from_rgba_unmultiplied([w, h], &image.into_raw()),
        page_size,
    ))
}

// ── Coordinate helpers ────────────────────────────────────────────────────────

fn pts_to_screen(x: f32, y: f32, page_size: [f32; 2], rect: egui::Rect) -> egui::Pos2 {
    egui::pos2(
        rect.min.x + (x / page_size[0]) * rect.width(),
        rect.min.y + (1.0 - y / page_size[1]) * rect.height(),
    )
}

fn point_to_seg_dist(p: egui::Pos2, a: egui::Pos2, b: egui::Pos2) -> f32 {
    let ab = b - a;
    let ap = p - a;
    let len_sq = ab.x * ab.x + ab.y * ab.y;
    if len_sq == 0.0 {
        return ap.length();
    }
    let t = ((ap.x * ab.x + ap.y * ab.y) / len_sq).clamp(0.0, 1.0);
    (p - (a + ab * t)).length()
}

fn layer_visible(layer: &Option<String>, vis: &HashMap<String, bool>) -> bool {
    match layer {
        None => true,
        Some(name) => *vis.get(name).unwrap_or(&true),
    }
}

fn find_hit(
    geo: &GeoData,
    pos: egui::Pos2,
    page_size: [f32; 2],
    rect: egui::Rect,
    layer_vis: &HashMap<String, bool>,
) -> Option<usize> {
    let thresh = 8.0f32;
    for s in &geo.segments {
        if !layer_visible(&s.layer, layer_vis) {
            continue;
        }
        let p1 = pts_to_screen(s.x1 as f32, s.y1 as f32, page_size, rect);
        let p2 = pts_to_screen(s.x2 as f32, s.y2 as f32, page_size, rect);
        if point_to_seg_dist(pos, p1, p2) < thresh {
            return Some(s.id);
        }
    }
    for r in &geo.rects {
        if !layer_visible(&r.layer, layer_vis) {
            continue;
        }
        let corners = [
            ((r.x, r.y), (r.x + r.w, r.y)),
            ((r.x + r.w, r.y), (r.x + r.w, r.y + r.h)),
            ((r.x + r.w, r.y + r.h), (r.x, r.y + r.h)),
            ((r.x, r.y + r.h), (r.x, r.y)),
        ];
        for ((x1, y1), (x2, y2)) in corners {
            let p1 = pts_to_screen(x1 as f32, y1 as f32, page_size, rect);
            let p2 = pts_to_screen(x2 as f32, y2 as f32, page_size, rect);
            if point_to_seg_dist(pos, p1, p2) < thresh {
                return Some(r.id);
            }
        }
    }
    for poly in &geo.polygons {
        if !layer_visible(&poly.layer, layer_vis) {
            continue;
        }
        let pts: Vec<egui::Pos2> = poly
            .points
            .iter()
            .map(|(x, y)| pts_to_screen(*x as f32, *y as f32, page_size, rect))
            .collect();
        for i in 0..pts.len() {
            if point_to_seg_dist(pos, pts[i], pts[(i + 1) % pts.len()]) < thresh {
                return Some(poly.id);
            }
        }
    }
    None
}

// ── Page navigation helpers ───────────────────────────────────────────────────

fn step_to_visible(current: u32, page_count: u32, hidden: &HashSet<u32>, dir: i32) -> u32 {
    let mut p = current;
    loop {
        let next = (p as i32 + dir).clamp(1, page_count as i32) as u32;
        if next == p {
            return current;
        }
        if !hidden.contains(&next) {
            return next;
        }
        p = next;
    }
}

fn page_label(pg: u32, names: &HashMap<u32, String>) -> String {
    match names.get(&pg) {
        Some(n) if !n.trim().is_empty() => n.trim().to_string(),
        _ => format!("Page {}", pg),
    }
}

// ── Config ────────────────────────────────────────────────────────────────────

fn config_dir() -> Option<std::path::PathBuf> {
    dirs::config_dir().map(|d| d.join("take-off"))
}

fn recent_path() -> Option<std::path::PathBuf> {
    config_dir().map(|d| d.join("recent.txt"))
}

fn load_recent_files() -> Vec<String> {
    recent_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|s| {
            s.lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn persist_recent_files(files: &[String]) {
    if let Some(path) = recent_path() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, files.join("\n"));
    }
}

fn push_recent(files: &mut Vec<String>, path: &str) {
    files.retain(|f| f != path);
    files.insert(0, path.to_string());
    files.truncate(10);
    persist_recent_files(files);
}

// ── GUI ───────────────────────────────────────────────────────────────────────

enum Screen {
    Landing {
        error: Option<String>,
    },
    Viewer {
        pdf_path: String,
        pdf_stem: String,
        page: u32,
        page_count: u32,
        geo: GeoData,
        page_size: [f32; 2],
        texture: Option<egui::TextureHandle>,
        render_error: Option<String>,
        selected: HashSet<usize>,
        zoom: f32,
        pan: egui::Vec2,
        hidden_pages: HashSet<u32>,
        page_names: HashMap<u32, String>,
        layers: Vec<String>,
        layer_visibility: HashMap<String, bool>,
        page_selection: HashSet<u32>,
        symbols: Vec<SymbolOccurrence>,
        selected_symbol: Option<String>,
        user_symbols: Vec<UserSymbol>,
        selected_user_symbol: Option<usize>,
        bottom_tab: BottomTab,
        show_ids: bool,
    },
}

#[derive(Clone, PartialEq)]
enum BottomTab {
    Layers,
    Symbols,
}

struct App {
    screen: Screen,
    recent_files: Vec<String>,
}

impl App {
    fn new(initial_path: Option<String>) -> Self {
        let recent_files = load_recent_files();
        let screen = match initial_path {
            Some(ref path) => Self::build_viewer(path),
            None => Screen::Landing { error: None },
        };
        let mut app = Self {
            screen,
            recent_files,
        };
        if let Some(path) = initial_path {
            push_recent(&mut app.recent_files, &path);
        }
        app
    }

    fn build_viewer(path: &str) -> Screen {
        let stem = Path::new(path)
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        match Document::load(path) {
            Ok(doc) => {
                let page_count = doc.get_pages().len() as u32;
                let layers = extract_all_layers(&doc);
                let layer_visibility: HashMap<String, bool> =
                    layers.iter().map(|n| (n.clone(), true)).collect();
                let geo = extract_geometry(&doc, 1);
                let page_size = get_page_size_pts(&doc, 1);
                let symbols = extract_symbols(&doc, 1);
                Screen::Viewer {
                    pdf_path: path.to_string(),
                    pdf_stem: stem.clone(),
                    page: 1,
                    page_count,
                    geo,
                    page_size,
                    texture: None,
                    render_error: None,
                    selected: HashSet::new(),
                    zoom: 1.0,
                    pan: egui::Vec2::ZERO,
                    hidden_pages: HashSet::new(),
                    page_names: HashMap::new(),
                    layers,
                    layer_visibility,
                    page_selection: HashSet::new(),
                    symbols,
                    selected_symbol: None,
                    user_symbols: Vec::new(),
                    selected_user_symbol: None,
                    bottom_tab: BottomTab::Layers,
                    show_ids: false,
                }
            }
            Err(e) => Screen::Landing {
                error: Some(format!("Failed to load PDF: {e}")),
            },
        }
    }

    fn change_page(&mut self, delta: i32) {
        let (cur_page, page_count, pdf_path, hidden) = match &self.screen {
            Screen::Viewer {
                page,
                page_count,
                pdf_path,
                hidden_pages,
                ..
            } => (*page, *page_count, pdf_path.clone(), hidden_pages.clone()),
            _ => return,
        };
        let new_page = step_to_visible(cur_page, page_count, &hidden, delta);
        if new_page == cur_page {
            return;
        }
        if let Screen::Viewer {
            page,
            geo,
            page_size,
            texture,
            render_error,
            selected,
            symbols,
            selected_symbol,
            user_symbols,
            selected_user_symbol,
            ..
        } = &mut self.screen
        {
            if let Ok(doc) = Document::load(&pdf_path) {
                *geo = extract_geometry(&doc, new_page);
                *page_size = get_page_size_pts(&doc, new_page);
                *symbols = extract_symbols(&doc, new_page);
            }
            *page = new_page;
            *texture = None;
            *render_error = None;
            selected.clear();
            *selected_symbol = None;
            user_symbols.clear();
            *selected_user_symbol = None;
        }
    }

    fn goto_page(&mut self, target: u32) {
        let pdf_path = match &self.screen {
            Screen::Viewer { pdf_path, .. } => pdf_path.clone(),
            _ => return,
        };
        if let Screen::Viewer {
            page,
            geo,
            page_size,
            texture,
            render_error,
            selected,
            symbols,
            selected_symbol,
            user_symbols,
            selected_user_symbol,
            ..
        } = &mut self.screen
        {
            if *page == target {
                return;
            }
            if let Ok(doc) = Document::load(&pdf_path) {
                *geo = extract_geometry(&doc, target);
                *page_size = get_page_size_pts(&doc, target);
                *symbols = extract_symbols(&doc, target);
            }
            *page = target;
            *texture = None;
            *render_error = None;
            selected.clear();
            *selected_symbol = None;
            user_symbols.clear();
            *selected_user_symbol = None;
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let dropped = ctx.input(|i| {
            i.raw
                .dropped_files
                .first()
                .and_then(|f| f.path.as_ref())
                .map(|p| p.to_string_lossy().to_string())
        });
        if let Some(path) = dropped {
            push_recent(&mut self.recent_files, &path);
            self.screen = App::build_viewer(&path);
        }

        match self.screen {
            Screen::Landing { .. } => self.show_landing(ctx),
            Screen::Viewer { .. } => self.show_viewer(ctx),
        }
    }
}

impl App {
    fn show_landing(&mut self, ctx: &egui::Context) {
        let error = match &self.screen {
            Screen::Landing { error } => error.clone(),
            _ => unreachable!(),
        };
        let recent_files = self.recent_files.clone();
        let mut picked: Option<String> = None;

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| {
                ui.heading(egui::RichText::new("Take Off").size(40.0).strong());
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new("PDF quantity take-off tool")
                        .size(16.0)
                        .weak(),
                );
                ui.add_space(32.0);
                let btn = egui::Button::new(egui::RichText::new("Open PDF…").size(18.0))
                    .min_size(egui::vec2(180.0, 48.0));
                if ui.add(btn).clicked() {
                    if let Some(p) = FileDialog::new().add_filter("PDF", &["pdf"]).pick_file() {
                        picked = Some(p.to_string_lossy().to_string());
                    }
                }
                ui.add_space(12.0);
                ui.label(egui::RichText::new("or drag & drop a PDF onto this window").weak());
                if let Some(err) = &error {
                    ui.add_space(12.0);
                    ui.colored_label(egui::Color32::RED, err.as_str());
                }
                if !recent_files.is_empty() {
                    ui.add_space(32.0);
                    ui.separator();
                    ui.add_space(8.0);
                    ui.label(egui::RichText::new("Recent Files").size(13.0).strong());
                    ui.add_space(6.0);
                    for path in &recent_files {
                        let name = Path::new(path)
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .to_string();
                        let resp = ui
                            .add(
                                egui::Button::new(egui::RichText::new(&name).size(13.0))
                                    .frame(false)
                                    .min_size(egui::vec2(240.0, 24.0)),
                            )
                            .on_hover_text(path);
                        if resp.clicked() {
                            picked = Some(path.clone());
                        }
                    }
                }
            });
        });

        if let Some(path) = picked {
            push_recent(&mut self.recent_files, &path);
            self.screen = App::build_viewer(&path);
        }
    }

    fn show_viewer(&mut self, ctx: &egui::Context) {
        // ── Lazy texture load ────────────────────────────────────────────────
        if let Screen::Viewer {
            texture,
            pdf_path,
            page,
            page_size,
            render_error,
            ..
        } = &mut self.screen
        {
            let page_idx = (*page - 1) as u16;
            if texture.is_none() && render_error.is_none() {
                match try_render_page(pdf_path, page_idx) {
                    Ok((img, true_size)) => {
                        *page_size = true_size;
                        *texture = Some(ctx.load_texture("pdf", img, egui::TextureOptions::LINEAR));
                    }
                    Err(e) => {
                        *render_error = Some(e);
                    }
                }
            }
        }

        // ── Extract clones ───────────────────────────────────────────────────
        let (
            geo,
            page_size,
            page,
            page_count,
            selected,
            render_error,
            texture_id,
            zoom,
            pan,
            hidden_pages,
            page_names,
            layers,
            layer_visibility,
            page_selection,
            symbols,
            selected_symbol,
            bottom_tab,
            user_symbols,
            selected_user_symbol,
            show_ids,
        ) = match &self.screen {
            Screen::Viewer {
                geo,
                page_size,
                page,
                page_count,
                selected,
                render_error,
                texture,
                zoom,
                pan,
                hidden_pages,
                page_names,
                layers,
                layer_visibility,
                page_selection,
                symbols,
                selected_symbol,
                bottom_tab,
                user_symbols,
                selected_user_symbol,
                show_ids,
                ..
            } => (
                geo.clone(),
                *page_size,
                *page,
                *page_count,
                selected.clone(),
                render_error.clone(),
                texture.as_ref().map(|t| t.id()),
                *zoom,
                *pan,
                hidden_pages.clone(),
                page_names.clone(),
                layers.clone(),
                layer_visibility.clone(),
                page_selection.clone(),
                symbols.clone(),
                selected_symbol.clone(),
                bottom_tab.clone(),
                user_symbols.clone(),
                *selected_user_symbol,
                *show_ids,
            ),
            _ => unreachable!(),
        };

        let recent_files = self.recent_files.clone();

        // ── Accumulators ──────────────────────────────────────────────────────
        let mut go_back = false;
        let mut page_delta = 0i32;
        let mut navigate_to: Option<u32> = None;
        let mut picked: Option<String> = None;
        let mut clicked_pos: Option<egui::Pos2> = None;
        let mut new_zoom = zoom;
        let mut new_pan = pan;
        let mut canvas_display_rect = egui::Rect::NOTHING;
        let mut new_hidden = hidden_pages.clone();
        let mut new_names = page_names.clone();
        let mut new_layer_vis = layer_visibility.clone();
        let mut new_page_sel = page_selection.clone();
        let mut select_layer: Option<String> = None;
        let mut new_bottom_tab = bottom_tab.clone();
        let mut new_selected_symbol = selected_symbol.clone();
        let mut do_find_symbol = false;
        let mut new_selected_user_symbol = selected_user_symbol;
        let mut new_show_ids = show_ids;

        // ── Ribbon ────────────────────────────────────────────────────────────
        egui::TopBottomPanel::top("ribbon").show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ribbon_group(ui, "FILE", |ui| {
                    if ui.button("← Back").clicked() {
                        go_back = true;
                    }
                    if ui.button("📂 Open").clicked() {
                        if let Some(p) = FileDialog::new().add_filter("PDF", &["pdf"]).pick_file() {
                            picked = Some(p.to_string_lossy().to_string());
                        }
                    }
                    ui.menu_button("Recent ▾", |ui| {
                        if recent_files.is_empty() {
                            ui.weak("No recent files");
                        } else {
                            for path in &recent_files {
                                let name = Path::new(path)
                                    .file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy();
                                if ui.button(name.as_ref()).on_hover_text(path).clicked() {
                                    picked = Some(path.clone());
                                    ui.close_menu();
                                }
                            }
                        }
                    });
                });

                ribbon_group(ui, "PAGES", |ui| {
                    ui.add_enabled_ui(page > 1, |ui| {
                        if ui.button("◀ Prev").clicked() {
                            page_delta = -1;
                        }
                    });
                    ui.label(
                        egui::RichText::new(format!(
                            "{} / {}",
                            page_label(page, &page_names),
                            page_count
                        ))
                        .strong(),
                    );
                    ui.add_enabled_ui(page < page_count, |ui| {
                        if ui.button("Next ▶").clicked() {
                            page_delta = 1;
                        }
                    });
                });

                ribbon_group(ui, "VIEW", |ui| {
                    if ui.button("Reset View").clicked() {
                        new_zoom = 1.0;
                        new_pan = egui::Vec2::ZERO;
                    }
                    if ui.selectable_label(new_show_ids, "IDs").clicked() {
                        new_show_ids = !new_show_ids;
                    }
                });

                ribbon_group(ui, "SYMBOLS", |ui| {
                    ui.add_enabled_ui(!selected.is_empty(), |ui| {
                        if ui
                            .button("Find Symbol")
                            .on_hover_text("Find all occurrences of the selected geometry pattern")
                            .clicked()
                        {
                            do_find_symbol = true;
                        }
                    });
                });

                if let Some(err) = &render_error {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.colored_label(egui::Color32::from_rgb(200, 130, 0), err);
                    });
                }
            });
            ui.add_space(6.0);
        });

        // ── Left panel: Pages + Layers ────────────────────────────────────────
        egui::SidePanel::left("pages_panel")
            .min_width(170.0)
            .max_width(240.0)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    // ── Pages ────────────────────────────────────────────────────
                    egui::CollapsingHeader::new(egui::RichText::new("Pages").strong())
                        .default_open(true)
                        .show(ui, |ui| {
                            for pg in 1..=page_count {
                                let is_hidden = new_hidden.contains(&pg);
                                let is_current = pg == page;

                                if is_current && !is_hidden {
                                    let row = ui.available_rect_before_wrap();
                                    ui.painter().rect_filled(
                                        egui::Rect::from_min_size(
                                            row.min,
                                            egui::vec2(row.width(), 22.0),
                                        ),
                                        2.0,
                                        egui::Color32::from_rgb(40, 100, 200).linear_multiply(0.15),
                                    );
                                }

                                ui.horizontal(|ui| {
                                    let mut checked = new_page_sel.contains(&pg);
                                    if ui.checkbox(&mut checked, "").changed() {
                                        if checked {
                                            new_page_sel.insert(pg);
                                        } else {
                                            new_page_sel.remove(&pg);
                                        }
                                    }

                                    let name_val = new_names.entry(pg).or_insert_with(String::new);
                                    let te_id = egui::Id::new(("page_name", pg));
                                    let te = egui::TextEdit::singleline(name_val)
                                        .id(te_id)
                                        .desired_width(ui.available_width() - 4.0)
                                        .hint_text(format!("Page {}", pg))
                                        .text_color(if is_hidden {
                                            egui::Color32::from_gray(130)
                                        } else {
                                            ui.visuals().text_color()
                                        });
                                    let resp = ui.add(te);
                                    if !is_hidden && resp.clicked() && !resp.changed() {
                                        navigate_to = Some(pg);
                                    }
                                    resp.context_menu(|ui| {
                                        if !is_hidden {
                                            if ui.button("Rename").clicked() {
                                                ctx.memory_mut(|m| m.request_focus(te_id));
                                                ui.close_menu();
                                            }
                                            if ui.button("Delete").clicked() {
                                                let targets: Vec<u32> =
                                                    if new_page_sel.contains(&pg) {
                                                        new_page_sel.iter().copied().collect()
                                                    } else {
                                                        vec![pg]
                                                    };
                                                for t in targets {
                                                    new_hidden.insert(t);
                                                    new_page_sel.remove(&t);
                                                }
                                                ui.close_menu();
                                            }
                                        } else if ui.button("Restore").clicked() {
                                            new_hidden.remove(&pg);
                                            ui.close_menu();
                                        }
                                    });
                                });
                            }
                        });

                    ui.add_space(4.0);

                    // ── Layers ───────────────────────────────────────────────────
                    egui::CollapsingHeader::new(egui::RichText::new("Layers").strong())
                        .default_open(true)
                        .show(ui, |ui| {
                            if layers.is_empty() {
                                ui.weak("No layers found in this PDF");
                            } else {
                                // Show All / Hide All
                                ui.horizontal(|ui| {
                                    if ui.small_button("All").clicked() {
                                        for v in new_layer_vis.values_mut() {
                                            *v = true;
                                        }
                                    }
                                    if ui.small_button("None").clicked() {
                                        for v in new_layer_vis.values_mut() {
                                            *v = false;
                                        }
                                    }
                                });
                                ui.add_space(2.0);
                                for layer_name in &layers {
                                    let vis =
                                        new_layer_vis.entry(layer_name.clone()).or_insert(true);
                                    ui.checkbox(vis, layer_name);
                                }
                            }
                        });
                });
            });

        // ── Bottom panel ──────────────────────────────────────────────────────
        egui::TopBottomPanel::bottom("bottom_panel")
            .min_height(110.0)
            .max_height(220.0)
            .resizable(true)
            .show(ctx, |ui| {
                ui.add_space(4.0);
                // Tab bar
                ui.horizontal(|ui| {
                    if ui.selectable_label(new_bottom_tab == BottomTab::Layers, "Layers").clicked() {
                        new_bottom_tab = BottomTab::Layers;
                    }
                    if ui.selectable_label(new_bottom_tab == BottomTab::Symbols, "Symbols").clicked() {
                        new_bottom_tab = BottomTab::Symbols;
                    }
                });
                ui.separator();

                match new_bottom_tab {
                    BottomTab::Layers => {
                        egui::ScrollArea::both().id_salt("layer_scroll").show(ui, |ui| {
                            egui::Grid::new("layer_grid")
                                .striped(true)
                                .min_col_width(120.0)
                                .spacing([16.0, 4.0])
                                .show(ui, |ui| {
                                    ui.strong("Layer");
                                    ui.strong("Elements");
                                    ui.strong("Selected");
                                    ui.end_row();

                                    let visible_layers: Vec<&String> = layers
                                        .iter()
                                        .filter(|n| *layer_visibility.get(*n).unwrap_or(&true))
                                        .collect();

                                    if visible_layers.is_empty() && layers.is_empty() {
                                        ui.weak("No layers");
                                        ui.end_row();
                                    }

                                    for layer_name in &visible_layers {
                                        let layer_ids: Vec<usize> = geo
                                            .segments.iter().filter(|s| s.layer.as_deref() == Some(layer_name.as_str())).map(|s| s.id)
                                            .chain(geo.rects.iter().filter(|r| r.layer.as_deref() == Some(layer_name.as_str())).map(|r| r.id))
                                            .chain(geo.polygons.iter().filter(|p| p.layer.as_deref() == Some(layer_name.as_str())).map(|p| p.id))
                                            .collect();
                                        let sel_count = layer_ids.iter().filter(|id| selected.contains(id)).count();
                                        let all_selected = !layer_ids.is_empty() && sel_count == layer_ids.len();
                                        let label_text = if all_selected {
                                            egui::RichText::new(layer_name.as_str()).strong()
                                        } else {
                                            egui::RichText::new(layer_name.as_str())
                                        };
                                        let resp = ui.add(
                                            egui::Label::new(label_text).sense(egui::Sense::click()),
                                        ).on_hover_text("Click to select / deselect all elements on this layer");
                                        if resp.clicked() {
                                            select_layer = Some(layer_name.to_string());
                                        }
                                        ui.label(layer_ids.len().to_string());
                                        ui.label(sel_count.to_string());
                                        ui.end_row();
                                    }

                                    let unassigned: Vec<usize> = geo
                                        .segments.iter().filter(|s| s.layer.is_none()).map(|s| s.id)
                                        .chain(geo.rects.iter().filter(|r| r.layer.is_none()).map(|r| r.id))
                                        .chain(geo.polygons.iter().filter(|p| p.layer.is_none()).map(|p| p.id))
                                        .collect();
                                    if !unassigned.is_empty() {
                                        let sel_count = unassigned.iter().filter(|id| selected.contains(id)).count();
                                        ui.weak("(no layer)");
                                        ui.label(unassigned.len().to_string());
                                        ui.label(sel_count.to_string());
                                        ui.end_row();
                                    }
                                });
                        });
                    }
                    BottomTab::Symbols => {
                        egui::ScrollArea::both().id_salt("symbol_scroll").show(ui, |ui| {
                            // ── User-defined symbols (geometric match) ──────────
                            if !user_symbols.is_empty() {
                                ui.strong("Found Symbols");
                                egui::Grid::new("user_symbol_grid")
                                    .striped(true)
                                    .min_col_width(120.0)
                                    .spacing([16.0, 4.0])
                                    .show(ui, |ui| {
                                        ui.strong("Name");
                                        ui.strong("Count");
                                        ui.end_row();
                                        for (i, sym) in user_symbols.iter().enumerate() {
                                            let is_sel = new_selected_user_symbol == Some(i);
                                            let label = egui::RichText::new(&sym.name)
                                                .color(if is_sel {
                                                    egui::Color32::from_rgb(50, 220, 50)
                                                } else {
                                                    ui.visuals().text_color()
                                                });
                                            let resp = ui.add(
                                                egui::Label::new(label).sense(egui::Sense::click()),
                                            ).on_hover_text("Click to highlight all instances on the canvas");
                                            if resp.clicked() {
                                                new_selected_user_symbol = if is_sel { None } else { Some(i) };
                                            }
                                            ui.label(sym.positions.len().to_string());
                                            ui.end_row();
                                        }
                                    });
                                ui.add_space(6.0);
                                ui.separator();
                                ui.add_space(4.0);
                            }

                            // ── XObject symbols ─────────────────────────────────
                            if symbols.is_empty() {
                                ui.weak("No symbols (Form XObjects) found on this page.");
                            } else {
                                egui::Grid::new("symbol_grid")
                                    .striped(true)
                                    .min_col_width(120.0)
                                    .spacing([16.0, 4.0])
                                    .show(ui, |ui| {
                                        ui.strong("Symbol");
                                        ui.strong("Count");
                                        ui.end_row();
                                        for sym in &symbols {
                                            let is_sel = new_selected_symbol.as_deref() == Some(&sym.key);
                                            let label = egui::RichText::new(&sym.display)
                                                .color(if is_sel {
                                                    egui::Color32::from_rgb(255, 190, 0)
                                                } else {
                                                    ui.visuals().text_color()
                                                });
                                            let resp = ui.add(
                                                egui::Label::new(label).sense(egui::Sense::click()),
                                            ).on_hover_text("Click to highlight all instances on the canvas");
                                            if resp.clicked() {
                                                new_selected_symbol = if is_sel {
                                                    None
                                                } else {
                                                    Some(sym.key.clone())
                                                };
                                            }
                                            ui.label(sym.positions.len().to_string());
                                            ui.end_row();
                                        }
                                    });
                            }
                        });
                    }
                }
                ui.add_space(4.0);
            });

        // ── Central PDF canvas ────────────────────────────────────────────────
        egui::CentralPanel::default().show(ctx, |ui| {
            let avail = ui.available_rect_before_wrap();
            let aspect = page_size[1] / page_size[0];

            let base_rect = {
                let (aw, ah) = (avail.width(), avail.height());
                if aw * aspect <= ah {
                    let h = aw * aspect;
                    egui::Rect::from_min_size(
                        egui::pos2(avail.min.x, avail.min.y + (ah - h) / 2.0),
                        egui::vec2(aw, h),
                    )
                } else {
                    let w = ah / aspect;
                    egui::Rect::from_min_size(
                        egui::pos2(avail.min.x + (aw - w) / 2.0, avail.min.y),
                        egui::vec2(w, ah),
                    )
                }
            };

            let pointer_in_canvas = ctx
                .input(|i| i.pointer.hover_pos())
                .map(|p| avail.contains(p))
                .unwrap_or(false);
            if pointer_in_canvas {
                let scroll_y = ctx.input(|i| i.smooth_scroll_delta.y);
                if scroll_y.abs() > 0.1 {
                    let factor = (1.0 + scroll_y * 0.003).clamp(0.1, 10.0);
                    let next_zoom = (new_zoom * factor).clamp(0.1, 30.0);
                    if let Some(mouse) = ctx.input(|i| i.pointer.hover_pos()) {
                        let f = next_zoom / new_zoom;
                        let bc = base_rect.center();
                        new_pan = new_pan * f + (mouse - bc) * (1.0 - f);
                    }
                    new_zoom = next_zoom;
                }
            }

            let center = base_rect.center() + new_pan;
            let display_rect = egui::Rect::from_center_size(
                center,
                egui::vec2(base_rect.width() * new_zoom, base_rect.height() * new_zoom),
            );
            canvas_display_rect = display_rect;

            let resp = ui.allocate_rect(avail, egui::Sense::click_and_drag());
            if resp.dragged_by(egui::PointerButton::Primary) {
                new_pan += resp.drag_delta();
            }
            if resp.clicked() {
                clicked_pos = resp.interact_pointer_pos();
            }

            if let Some(tid) = texture_id {
                ui.painter().image(
                    tid,
                    display_rect,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    egui::Color32::WHITE,
                );
            } else {
                ui.painter()
                    .rect_filled(display_rect, 0.0, egui::Color32::WHITE);
                ui.painter().rect_stroke(
                    display_rect,
                    0.0,
                    egui::Stroke::new(1.0, egui::Color32::from_gray(180)),
                    egui::StrokeKind::Outside,
                );
            }

            let painter = ui.painter();

            for s in &geo.segments {
                if !layer_visible(&s.layer, &layer_visibility) {
                    continue;
                }
                let p1 = pts_to_screen(s.x1 as f32, s.y1 as f32, page_size, display_rect);
                let p2 = pts_to_screen(s.x2 as f32, s.y2 as f32, page_size, display_rect);
                let color = if selected.contains(&s.id) {
                    egui::Color32::from_rgb(255, 190, 0)
                } else {
                    egui::Color32::from_rgba_unmultiplied(30, 120, 255, 200)
                };
                painter.line_segment([p1, p2], egui::Stroke::new(1.5, color));
                if show_ids {
                    let mid = egui::pos2((p1.x + p2.x) / 2.0, (p1.y + p2.y) / 2.0);
                    painter.text(
                        mid,
                        egui::Align2::CENTER_CENTER,
                        s.id.to_string(),
                        egui::FontId::monospace(8.0),
                        egui::Color32::BLACK,
                    );
                }
            }

            for r in &geo.rects {
                if !layer_visible(&r.layer, &layer_visibility) {
                    continue;
                }
                let tl = pts_to_screen(r.x as f32, (r.y + r.h) as f32, page_size, display_rect);
                let br = pts_to_screen((r.x + r.w) as f32, r.y as f32, page_size, display_rect);
                let color = if selected.contains(&r.id) {
                    egui::Color32::from_rgb(255, 190, 0)
                } else {
                    egui::Color32::from_rgba_unmultiplied(0, 180, 80, 200)
                };
                let rr = egui::Rect::from_two_pos(tl, br);
                painter.rect_stroke(
                    rr,
                    0.0,
                    egui::Stroke::new(1.5, color),
                    egui::StrokeKind::Outside,
                );
                if show_ids {
                    painter.text(
                        rr.center(),
                        egui::Align2::CENTER_CENTER,
                        r.id.to_string(),
                        egui::FontId::monospace(8.0),
                        egui::Color32::BLACK,
                    );
                }
            }

            for poly in &geo.polygons {
                if !layer_visible(&poly.layer, &layer_visibility) {
                    continue;
                }
                let pts: Vec<egui::Pos2> = poly
                    .points
                    .iter()
                    .map(|(x, y)| pts_to_screen(*x as f32, *y as f32, page_size, display_rect))
                    .collect();
                let color = if selected.contains(&poly.id) {
                    egui::Color32::from_rgb(255, 190, 0)
                } else {
                    egui::Color32::from_rgba_unmultiplied(220, 50, 50, 200)
                };
                for i in 0..pts.len() {
                    painter.line_segment(
                        [pts[i], pts[(i + 1) % pts.len()]],
                        egui::Stroke::new(1.5, color),
                    );
                }
                if show_ids && !pts.is_empty() {
                    let cx = pts.iter().map(|p| p.x).sum::<f32>() / pts.len() as f32;
                    let cy = pts.iter().map(|p| p.y).sum::<f32>() / pts.len() as f32;
                    painter.text(
                        egui::pos2(cx, cy),
                        egui::Align2::CENTER_CENTER,
                        poly.id.to_string(),
                        egui::FontId::monospace(8.0),
                        egui::Color32::BLACK,
                    );
                }
            }

            // ── User symbol markers (green) ───────────────────────────────────
            if let Some(idx) = new_selected_user_symbol {
                if let Some(sym) = user_symbols.get(idx) {
                    let stroke = egui::Stroke::new(2.0, egui::Color32::from_rgb(30, 210, 30));
                    for &(px, py) in &sym.positions {
                        let c = pts_to_screen(px as f32, py as f32, page_size, display_rect);
                        let r = 10.0f32;
                        painter.circle_stroke(c, r, stroke);
                        painter.line_segment(
                            [egui::pos2(c.x - r, c.y), egui::pos2(c.x + r, c.y)],
                            stroke,
                        );
                        painter.line_segment(
                            [egui::pos2(c.x, c.y - r), egui::pos2(c.x, c.y + r)],
                            stroke,
                        );
                    }
                }
            }

            // ── XObject symbol markers (orange) ──────────────────────────────
            if let Some(ref key) = new_selected_symbol {
                if let Some(sym) = symbols.iter().find(|s| &s.key == key) {
                    let stroke = egui::Stroke::new(2.0, egui::Color32::from_rgb(255, 80, 0));
                    for &(px, py) in &sym.positions {
                        let c = pts_to_screen(px as f32, py as f32, page_size, display_rect);
                        let r = 8.0f32;
                        painter.circle_stroke(c, r, stroke);
                        painter.line_segment(
                            [egui::pos2(c.x - r, c.y), egui::pos2(c.x + r, c.y)],
                            stroke,
                        );
                        painter.line_segment(
                            [egui::pos2(c.x, c.y - r), egui::pos2(c.x, c.y + r)],
                            stroke,
                        );
                    }
                }
            }
        });

        // ── Apply actions ─────────────────────────────────────────────────────
        if go_back {
            self.screen = Screen::Landing { error: None };
            return;
        }
        if let Some(path) = picked {
            push_recent(&mut self.recent_files, &path);
            self.screen = App::build_viewer(&path);
            return;
        }
        if page_delta != 0 {
            self.change_page(page_delta);
            return;
        }
        if let Some(target) = navigate_to {
            self.goto_page(target);
            return;
        }

        if let Some(pos) = clicked_pos {
            if let Screen::Viewer {
                geo,
                page_size,
                selected,
                layer_visibility,
                ..
            } = &mut self.screen
            {
                if let Some(id) =
                    find_hit(geo, pos, *page_size, canvas_display_rect, layer_visibility)
                {
                    if selected.contains(&id) {
                        selected.remove(&id);
                    } else {
                        selected.insert(id);
                    }
                }
            }
        }

        if let Some(layer_name) = select_layer {
            if let Screen::Viewer { geo, selected, .. } = &mut self.screen {
                let ids: Vec<usize> = geo
                    .segments
                    .iter()
                    .filter(|s| s.layer.as_deref() == Some(&layer_name))
                    .map(|s| s.id)
                    .chain(
                        geo.rects
                            .iter()
                            .filter(|r| r.layer.as_deref() == Some(&layer_name))
                            .map(|r| r.id),
                    )
                    .chain(
                        geo.polygons
                            .iter()
                            .filter(|p| p.layer.as_deref() == Some(&layer_name))
                            .map(|p| p.id),
                    )
                    .collect();
                let all_selected = !ids.is_empty() && ids.iter().all(|id| selected.contains(id));
                if all_selected {
                    for id in ids {
                        selected.remove(&id);
                    }
                } else {
                    for id in ids {
                        selected.insert(id);
                    }
                }
            }
        }

        if do_find_symbol {
            if let Screen::Viewer {
                geo,
                user_symbols,
                selected_user_symbol,
                bottom_tab,
                ..
            } = &mut self.screen
            {
                let template_ids: HashSet<usize> = selected.iter().copied().collect();
                let positions = find_symbol_instances(geo, &template_ids);
                let name = format!("Symbol {}", user_symbols.len() + 1);
                let new_idx = user_symbols.len();
                user_symbols.push(UserSymbol { name, positions });
                *selected_user_symbol = Some(new_idx);
                *bottom_tab = BottomTab::Symbols;
                return;
            }
        }

        if let Screen::Viewer {
            zoom,
            pan,
            hidden_pages,
            page_names,
            page,
            page_count,
            layer_visibility,
            page_selection,
            selected_symbol,
            bottom_tab,
            selected_user_symbol,
            show_ids,
            ..
        } = &mut self.screen
        {
            *zoom = new_zoom;
            *pan = new_pan;
            *page_names = new_names;
            *hidden_pages = new_hidden.clone();
            *layer_visibility = new_layer_vis;
            *page_selection = new_page_sel;
            *selected_symbol = new_selected_symbol;
            *bottom_tab = new_bottom_tab;
            *selected_user_symbol = new_selected_user_symbol;
            *show_ids = new_show_ids;

            // If current page was just hidden, jump to nearest visible
            if new_hidden.contains(page) {
                let fwd = step_to_visible(*page, *page_count, &new_hidden, 1);
                let bwd = step_to_visible(*page, *page_count, &new_hidden, -1);
                let target = if fwd != *page { fwd } else { bwd };
                if target != *page {
                    let _cur = *page;
                    drop((page, page_count));
                    self.goto_page(target);
                }
            }
        }
    }
}

// ── Ribbon helper ─────────────────────────────────────────────────────────────

fn ribbon_group(ui: &mut egui::Ui, label: &str, add_contents: impl FnOnce(&mut egui::Ui)) {
    ui.vertical(|ui| {
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            add_contents(ui);
            ui.add_space(4.0);
        });
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            ui.weak(egui::RichText::new(label).size(9.0));
        });
    });
    ui.separator();
}

// ── GUI entry ─────────────────────────────────────────────────────────────────

fn run_gui(initial_path: Option<String>) {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Take Off")
            .with_inner_size([1200.0, 700.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "Take Off",
        options,
        Box::new(|_cc| Ok(Box::new(App::new(initial_path)))),
    )
    .unwrap();
}

fn main() {
    let pdf_path = std::env::args().nth(1);
    run_gui(pdf_path);
}
