//! Independent C1/C2 public-consumer regressions. Mathematical expectations are
//! derived from architecture/numerics/persistence, not the CPU evaluator.
use sha2::{Digest, Sha256};
use std::{
    io::{Cursor, Read, Seek, SeekFrom},
    sync::Arc,
};
use visualysium_core::{ops::*, *};
fn raw_hash(bytes: &[u8]) -> ContentHash {
    ContentHash(Sha256::digest(bytes).into())
}
fn typed_hash(tag: &[u8], bytes: &[u8]) -> ContentHash {
    let mut h = Sha256::new();
    h.update((tag.len() as u64).to_le_bytes());
    h.update(tag);
    h.update(bytes);
    ContentHash(h.finalize().into())
}
fn pixel(x: u32, y: u32) -> [f32; 4] {
    [
        x as f32 / 64. - 2.,
        y as f32 / 8. + 2.,
        0.25,
        [0., 1e-9, 0.25, 0.5, 1.][((x + 3 * y) % 5) as usize],
    ]
}
fn tile_bytes(w: u32, h: u32, mut sample: impl FnMut(u32, u32) -> [f32; 4]) -> Vec<u8> {
    let mut b = b"VLYSTILE".to_vec();
    b.extend(1u16.to_le_bytes());
    b.extend((w as u16).to_le_bytes());
    b.extend((h as u16).to_le_bytes());
    b.extend([4, 1]);
    for y in 0..h {
        for x in 0..w {
            for f in sample(x, y) {
                b.extend(f.to_le_bytes());
            }
        }
    }
    b
}
fn put(store: &MemoryBlobStore, kind: BlobKind, b: &[u8]) -> ContentHash {
    store
        .put(
            kind,
            &mut Cursor::new(b),
            b.len() as u64,
            &CancelToken::default(),
        )
        .unwrap()
}
fn doc(w: u32, h: u32) -> (Document, MemoryBlobStore) {
    let store = MemoryBlobStore::default();
    let mut index = vec![];
    for y in 0..h.div_ceil(256) {
        for x in 0..w.div_ceil(256) {
            let tw = (w - x * 256).min(256);
            let th = (h - y * 256).min(256);
            let b = tile_bytes(tw, th, |xx, yy| pixel(x * 256 + xx, y * 256 + yy));
            let hash = put(&store, BlobKind::LinearPixels, &b);
            assert_eq!(hash, raw_hash(&b));
            index.push(TileEntry {
                coord: TileCoord { x, y, mip: 0 },
                hash,
                width: tw as u16,
                height: th as u16,
                channels: 4,
                byte_length: b.len() as u32,
            });
        }
    }
    let r = SourceRecord::new(None, w, h, 4, index, "independent formula".into()).unwrap();
    let id = r.id();
    let sources = Arc::new(SourceStore::new(vec![r], store.shared()).unwrap());
    (
        Document::new(
            DocumentState::from_source(id, &sources).unwrap(),
            sources,
            HistoryLimits::default(),
        )
        .unwrap(),
        store,
    )
}
fn edit(d: &Document, ev: f32) -> EditCommand {
    EditCommand::SetOperation {
        layer: d.snapshot().state.roots()[0],
        at: 0,
        operation: Operation::new(OperationKind::Exposure { ev }).unwrap(),
    }
}
fn req(d: &Document, mip: u8) -> RenderRequest {
    let c = d.snapshot().state.canvas().clone();
    RenderRequest {
        snapshot: d.snapshot(),
        preview: None,
        view_epoch: 19,
        roi: RectI {
            x: 0,
            y: 0,
            width: c.width,
            height: c.height,
        },
        mip,
        purpose: RenderPurpose::Export,
        quality: Quality::Full,
        colour: ColourPipeline::working(),
        cancel: CancelToken::default(),
    }
}
fn state(
    s: &DocumentSnapshot,
    roots: Vec<LayerId>,
    layers: Vec<Layer>,
) -> Result<DocumentState, CoreError> {
    DocumentState::new(
        s.state.canvas().clone(),
        roots,
        layers,
        None,
        ProfileSet::default(),
        Metadata::default(),
        &s.sources,
    )
}
#[test]
fn exact_bytes_padding_rejection_and_cross_tile_rows() {
    let (d, store) = doc(513, 7);
    let s = d.snapshot();
    let source = s.state.source();
    let r = s.sources.record(source).unwrap();
    assert_eq!(r.original(), None);
    let assembled = s
        .sources
        .assemble(source, &ResourceLimits::default(), &CancelToken::default())
        .unwrap();
    for y in 0..7 {
        for x in 0..513 {
            let at = ((y * 513 + x) * 4) as usize;
            assert_eq!(&assembled.pixels()[at..at + 4], pixel(x, y));
        }
    }
    for e in r.tiles() {
        let t = s
            .sources
            .tile(source, e.coord, &CancelToken::default())
            .unwrap();
        assert_eq!(t.padded_samples().len(), 256 * 256 * 4);
        for y in 0..256 {
            for x in 0..256 {
                if x >= t.width() || y >= t.height() {
                    assert_eq!(t.sample(x, y), [0.; 4]);
                }
            }
        }
        let b = tile_bytes(t.width(), t.height(), |x, y| pixel(e.coord.x * 256 + x, y));
        assert_eq!(t.encode(), b);
        assert_eq!(t.hash(), raw_hash(&b));
    }
    let good = tile_bytes(1, 1, |_, _| [-2., 4., 3., 0.]);
    for at in [0, 8, 10, 12, 14, 15] {
        let mut b = good.clone();
        b[at] = 255;
        assert!(LinearTile::decode(&b, &ResourceLimits::default()).is_err());
    }
    for n in [0, 1, 15, 16, 31] {
        assert!(LinearTile::decode(&good[..n], &ResourceLimits::default()).is_err());
    }
    let mask = LinearTile::with_channels(1, 1, 1, &[0.5], &ResourceLimits::default())
        .unwrap()
        .encode();
    let hash = put(&store, BlobKind::LinearPixels, &mask);
    let bad = SourceRecord::new(
        None,
        1,
        1,
        4,
        vec![TileEntry {
            coord: TileCoord { x: 0, y: 0, mip: 0 },
            hash,
            width: 1,
            height: 1,
            channels: 4,
            byte_length: 32,
        }],
        "forged".into(),
    )
    .unwrap();
    assert!(SourceStore::new(vec![bad], store.shared()).is_err());
    for coord in [
        TileCoord { x: 3, y: 0, mip: 0 },
        TileCoord {
            x: 0,
            y: 0,
            mip: 18,
        },
        TileCoord {
            x: u32::MAX,
            y: 0,
            mip: 0,
        },
    ] {
        assert!(s
            .sources
            .tile(source, coord, &CancelToken::default())
            .is_err());
    }
}
#[test]
fn exposure_mip_and_roi_match_independent_f64_formula() {
    for width in [257, 513] {
        let (mut d, store) = doc(width, 7);
        let e = edit(&d, 1.);
        d.apply(d.revision(), e).unwrap();
        let renderer = Renderer::new(
            RendererConfig {
                preference: BackendPreference::Cpu,
                threads: 1,
                ..Default::default()
            },
            store.shared(),
            None,
        )
        .unwrap();
        let frame = renderer
            .render(&d.snapshot(), &CancelToken::default())
            .unwrap();
        for y in 0..7 {
            for x in 0..width {
                let mut p = pixel(x, y);
                for c in &mut p[..3] {
                    *c *= 2.;
                }
                assert_eq!(
                    &frame.pixels()
                        [((y * width + x) * 4) as usize..((y * width + x + 1) * 4) as usize],
                    p
                );
            }
        }
        // One mip level: exact 2x2 area including odd right/bottom edges.
        let result = renderer.submit(req(&d, 1)).unwrap().wait().unwrap();
        for (coord, tile) in &result.pixels.tiles {
            for y in 0..tile.height() {
                for x in 0..tile.width() {
                    let xx = (coord.x * 256 + x) * 2;
                    let yy = (coord.y * 256 + y) * 2;
                    let mut sum = [0f64; 4];
                    let mut n = 0.;
                    for y0 in yy..(yy + 2).min(7) {
                        for x0 in xx..(xx + 2).min(width) {
                            let p = pixel(x0, y0);
                            for c in 0..3 {
                                sum[c] += p[c] as f64 * 2. * p[3] as f64;
                            }
                            sum[3] += p[3] as f64;
                            n += 1.;
                        }
                    }
                    let p = tile.sample(x, y);
                    assert!((p[3] as f64 - sum[3] / n).abs() < 6e-8);
                    for c in 0..3 {
                        let expected = if sum[3] / n > 1e-8 {
                            sum[c] / sum[3]
                        } else {
                            0.
                        };
                        assert!(
                            (p[c] as f64 - expected).abs() < 2e-6,
                            "{width} {xx}/{yy}/{c}: {} vs {expected}",
                            p[c]
                        );
                    }
                }
            }
        }
        let mut roi = req(&d, 1);
        roi.roi = RectI {
            x: 256,
            y: 0,
            width: width - 256,
            height: 7,
        };
        let cropped = renderer.submit(roi).unwrap().wait().unwrap();
        for (c, t) in &cropped.pixels.tiles {
            let full = result.pixels.tiles.iter().find(|(cc, _)| cc == c).unwrap();
            assert_eq!(t.encode(), full.1.encode());
        }
    }
}
#[test]
fn history_atomicity_gesture_snapshots_and_stale_patch() {
    let (mut d, _) = doc(257, 7);
    let base = d.snapshot();
    let project = d.project_hash().unwrap();
    assert!(matches!(
        d.apply(Revision(99), edit(&d, 1.)),
        Err(CoreError::RevisionConflict { .. })
    ));
    assert_eq!(d.project_hash().unwrap(), project);
    let tx = d.begin(d.revision(), "gesture".into()).unwrap();
    for ev in [1., 2., 3.] {
        let p = d.update(tx, edit(&d, ev)).unwrap();
        assert_ne!(p.snapshot.state_id, base.state_id);
        assert_eq!(d.snapshot().state_id, base.state_id);
    }
    d.commit(tx).unwrap();
    assert_eq!(d.revision(), Revision(1));
    let end = d.snapshot().state_id;
    d.undo().unwrap();
    assert_eq!(d.snapshot().state_id, base.state_id);
    assert_eq!(d.revision(), Revision(2));
    assert!(!d.document_dirty());
    d.redo().unwrap();
    assert_eq!(d.snapshot().state_id, end);
    assert_eq!(d.revision(), Revision(3));
    let tx = d.begin(d.revision(), "abort".into()).unwrap();
    d.update(tx, edit(&d, -1.)).unwrap();
    d.abort(tx).unwrap();
    assert_eq!(d.snapshot().state_id, end);
    let sid = d
        .name_snapshot(d.revision(), "saved exposure".into())
        .unwrap();
    d.mark_saved().unwrap();
    assert!(!d.project_dirty().unwrap());
    d.remove_snapshot(sid).unwrap();
    assert!(d.project_dirty().unwrap());
    d.undo().unwrap();
    d.restore_snapshot(d.revision(), sid).unwrap();
    let before = d.project_hash().unwrap();
    let rev = d.revision();
    let layer = d.snapshot().state.roots()[0];
    assert_eq!(
        d.apply(
            rev,
            EditCommand::PaintTiles {
                layer,
                before: TileOverlay::default().hash(),
                patch: TilePatch {
                    base: base.state_id,
                    tiles: Default::default()
                }
            }
        )
        .unwrap_err(),
        CoreError::StalePreimage
    );
    assert_eq!(d.project_hash().unwrap(), before);
    assert_eq!(d.revision(), rev);
    d.undo().unwrap();
    d.apply(d.revision(), edit(&d, -2.)).unwrap();
    assert!(d.redo().is_err());
}
#[test]
fn graph_constraints_locks_and_operation_identity() {
    let (mut d, _) = doc(1, 1);
    let s = d.snapshot();
    let raster = s.state.layer(s.state.roots()[0]).unwrap().clone();
    let mut group = Layer::raster("group".into(), s.state.source());
    group.kind = LayerKind::Group {
        children: vec![raster.id],
    };
    assert!(state(
        &s,
        vec![group.id, raster.id],
        vec![group.clone(), raster.clone()]
    )
    .is_err());
    let mut cycle = group.clone();
    cycle.kind = LayerKind::Group {
        children: vec![cycle.id],
    };
    assert!(state(&s, vec![cycle.id], vec![cycle]).is_err());
    assert!(state(&s, vec![], vec![raster.clone()]).is_err());
    let mut clipped = raster.clone();
    clipped.clipped_to = Some(clipped.id);
    assert!(state(&s, vec![clipped.id], vec![clipped]).is_err());
    let mut adjustment = Layer::raster("adjust".into(), s.state.source());
    adjustment.kind = LayerKind::Adjustment { ops: vec![] };
    adjustment.blend = BlendMode::Multiply;
    assert!(state(&s, vec![adjustment.id], vec![adjustment.clone()]).is_err());
    adjustment.blend = BlendMode::Normal;
    adjustment.kind = LayerKind::Adjustment {
        ops: vec![Operation::new(OperationKind::Resample {
            transform: Homography::default(),
            sampling: Sampling::Nearest,
        })
        .unwrap()],
    };
    assert!(state(&s, vec![adjustment.id], vec![adjustment]).is_err());
    let mut locked = raster.clone();
    locked.locked = true;
    let root = group.id;
    let mut nested = Document::new(
        state(&s, vec![root], vec![group, locked]).unwrap(),
        s.sources.clone(),
        HistoryLimits::default(),
    )
    .unwrap();
    let h = nested.project_hash().unwrap();
    assert!(nested
        .apply(nested.revision(), EditCommand::RemoveLayer { layer: root })
        .is_err());
    assert_eq!(nested.project_hash().unwrap(), h);
    d.apply(
        d.revision(),
        EditCommand::SetLayer {
            layer: raster.id,
            patch: LayerPatch {
                locked: Some(true),
                ..Default::default()
            },
        },
    )
    .unwrap();
    assert_eq!(
        d.apply(d.revision(), edit(&d, 1.)).unwrap_err(),
        CoreError::Locked(raster.id)
    );
    let mut chain = vec![raster.clone()];
    let mut id = raster.id;
    for _ in 0..65 {
        let mut g = Layer::raster("depth".into(), s.state.source());
        g.kind = LayerKind::Group { children: vec![id] };
        id = g.id;
        chain.push(g);
    }
    assert!(state(&s, vec![id], chain).is_err());
}
#[test]
fn all_typed_operation_parameters_and_blend_tags_survive_validation() {
    let (d, _) = doc(1, 1);
    let s = d.snapshot();
    let kinds = vec![
        OperationKind::Exposure { ev: -2. },
        OperationKind::Brightness { amount: 0.2 },
        OperationKind::Contrast { gain: 1.2 },
        OperationKind::Gamma { gamma: 2.2 },
        OperationKind::ShadowHighlight {
            shadow_ev: 0.25,
            highlight_ev: -0.5,
        },
        OperationKind::BlackWhite {
            black: -1.,
            white: 2.,
        },
        OperationKind::TemperatureTint {
            kelvin: 5000.,
            tint: 0.01,
            baseline_kelvin: 6500.,
            baseline_tint: 0.,
        },
        OperationKind::RgbGain {
            gains: [0.5, 1., 2.],
        },
        OperationKind::HueSaturation {
            degrees: 123.,
            saturation: 2.,
        },
        OperationKind::Vibrance { amount: -0.2 },
        OperationKind::Levels {
            channels: std::array::from_fn(|_| LevelChannel {
                gamma: 1.2,
                ..Default::default()
            }),
        },
        OperationKind::Curves {
            scopes: Box::new(std::array::from_fn(|_| {
                std::array::from_fn(|_| Curve {
                    nodes: vec![[0., -1.], [0.5, 0.75], [1., 2.]],
                })
            })),
        },
        OperationKind::GaussianBlur { sigma_px: 3. },
        OperationKind::Unsharp {
            amount: 1.5,
            sigma_px: 2.,
            threshold: 0.1,
        },
        OperationKind::BilateralDenoise {
            spatial_px: 3.,
            range: 0.2,
            strength: 0.5,
        },
        OperationKind::Vignette {
            center: [0.2, 0.7],
            radii: [0.3, 0.9],
            softness: 0.1,
            ev: -2.,
        },
        OperationKind::CubeLut {
            edge: 2,
            shaper: Some(vec![[0.; 3], [1.; 3]]),
            entries: vec![[0.25, 0.5, 0.75]; 8],
            min: [-1.; 3],
            max: [2.; 3],
            domain: LutDomain::ExtendedDisplay,
        },
        OperationKind::Resample {
            transform: Homography::default(),
            sampling: Sampling::Lanczos3,
        },
    ];
    let ops: Vec<_> = kinds
        .into_iter()
        .map(|k| Operation::new(k).unwrap())
        .collect();
    assert_eq!(ops.len(), 18);
    let expected = serde_json::to_value(&ops).unwrap();
    let mut layer = s.state.layer(s.state.roots()[0]).unwrap().clone();
    if let LayerKind::Raster { ops: o, .. } = &mut layer.kind {
        *o = ops.clone();
    }
    for blend in [
        BlendMode::Normal,
        BlendMode::Multiply,
        BlendMode::Screen,
        BlendMode::Overlay,
        BlendMode::SoftLight,
        BlendMode::HardLight,
        BlendMode::Darken,
        BlendMode::Lighten,
        BlendMode::ColourDodge,
        BlendMode::ColourBurn,
        BlendMode::Difference,
        BlendMode::Exclusion,
        BlendMode::Hue,
        BlendMode::Saturation,
        BlendMode::Colour,
        BlendMode::Luminosity,
    ] {
        layer.blend = blend;
        let st = state(&s, vec![layer.id], vec![layer.clone()]).unwrap();
        let restored = st.layer(layer.id).unwrap();
        assert_eq!(restored.blend, blend);
        if let LayerKind::Raster { ops, .. } = &restored.kind {
            assert_eq!(serde_json::to_value(ops).unwrap(), expected);
        } else {
            panic!("lost raster");
        }
    }
    for k in [
        OperationKind::Exposure { ev: f32::NAN },
        OperationKind::Gamma { gamma: 0. },
        OperationKind::TemperatureTint {
            kelvin: 1999.,
            tint: 0.,
            baseline_kelvin: 6500.,
            baseline_tint: 0.,
        },
        OperationKind::GaussianBlur { sigma_px: 129. },
        OperationKind::BlackWhite {
            black: 1.,
            white: 1.,
        },
        OperationKind::RgbGain {
            gains: [1., f32::INFINITY, 1.],
        },
    ] {
        assert!(Operation::new(k).is_err());
    }
    let mut bad = ops[0].clone();
    bad.algorithm_version = 2;
    assert!(bad.validate().is_err());
    let mut duplicate = ops.clone();
    duplicate.push(ops[0].clone());
    if let LayerKind::Raster { ops, .. } = &mut layer.kind {
        *ops = duplicate;
    }
    assert!(state(&s, vec![layer.id], vec![layer.clone()]).is_err());
    if let LayerKind::Raster { ops, .. } = &mut layer.kind {
        *ops = (0..257)
            .map(|_| Operation::new(OperationKind::Exposure { ev: 0. }).unwrap())
            .collect();
    }
    assert!(state(&s, vec![layer.id], vec![layer]).is_err());
}
#[test]
fn independent_canonical_state_and_project_hash_vector() {
    let (d, _) = doc(1, 1);
    let s = d.snapshot();
    let layer = "00000000-0000-4000-8000-000000000011";
    let operation = "00000000-0000-4000-8000-000000000012";
    // Literal canonical order/number spelling. Only source identity comes from fixture setup;
    // it is separately bound to independently constructed tile bytes above.
    assert_eq!(s.state.source().0, typed_hash(b"source-v1", br#"[null,1,1,4,[{"byte_length":32,"channels":4,"coord":{"mip":0,"x":0,"y":0},"hash":"2beb898e7bda979a63ac324416c759325af5f13da6a1fbb61c3041d364a9fd41","height":1,"width":1}],"independent formula",{"decode":null,"engine":"core","engine_version":"1","input_profile":null,"orientation":1,"warnings":[]}]"#));
    let source = "\"c80c8566ee92c0665a7a09de57151cb97d13a0cb151d213229005a4149e1ba07\"";
    let literal = format!(
        r#"{{"canvas":{{"dpi_x":300.0,"dpi_y":300.0,"height":1,"width":1}},"layers":{{"{layer}":{{"blend":"Normal","clipped_to":null,"id":"{layer}","kind":{{"Raster":{{"edits":[],"ops":[{{"algorithm_version":1,"enabled":true,"id":"{operation}","kind":{{"Exposure":{{"ev":0}}}}}}],"source":{source}}}}},"locked":false,"mask":null,"name":"independent","opacity":1.0,"transform":[1.0,0,0,0,1.0,0,0,0,1.0],"visible":true}}}},"metadata":{{"fields":{{"a":"first","z":"last"}},"original_exif":null,"original_iptc":null,"original_xmp":null}},"profiles":{{"input":null,"output":null,"proof":null}},"roots":["{layer}"],"selection":null}}"#
    );
    let input = literal
        .replace(r#""a":"first","z":"last""#, r#""z":"last","a":"first""#)
        .replace(r#""ev":0"#, r#""ev":-0.0"#);
    let st: DocumentState = serde_json::from_str(&input).unwrap();
    let expected = typed_hash(b"document-state-v1", literal.as_bytes());
    assert_eq!(&*canonical_bytes(&st).unwrap(), literal.as_bytes());
    assert_eq!(st.state_id().unwrap().0, expected);
    let mut d = Document::new(st, s.sources.clone(), HistoryLimits::default()).unwrap();
    let hex: String = expected.0.iter().map(|v| format!("{v:02x}")).collect();
    let project = format!(r#"[{{"names":[],"state":"{hex}"}},[],0]"#);
    assert_eq!(
        d.project_hash().unwrap(),
        typed_hash(b"project-roots-v1", project.as_bytes())
    );
    // The approved timestamp addition affects nonempty history only. Build its
    // expected bytes explicitly from the persisted tuple contract, retaining
    // the state and empty-history oracles above unchanged.
    d.name_snapshot(d.revision(), "fixed".into()).unwrap();
    let capture = d.capture_project().unwrap();
    let mut index: ProjectIndex =
        serde_json::from_slice(&serde_json::to_vec(&capture).unwrap()).unwrap();
    let named: SnapshotId =
        serde_json::from_str("\"00000000-0000-4000-8000-000000000013\"").unwrap();
    let (_, entry) = index.current.names.pop_first().unwrap();
    index.current.names.insert(named, entry);
    let (_, entry) = index.history[0].after.names.pop_first().unwrap();
    index.history[0].after.names.insert(named, entry);
    index.history[0].id = serde_json::from_str("\"00000000-0000-4000-8000-000000000014\"").unwrap();
    index.history[0].committed_at_ms = 1234;
    let page = format!(
        r#"{{"names":[["00000000-0000-4000-8000-000000000013","fixed","{hex}"]],"state":"{hex}"}}"#
    );
    let nonempty = format!(
        r#"[{page},[["00000000-0000-4000-8000-000000000014","fixed",1234,{{"names":[],"state":"{hex}"}},{page}]],1]"#
    );
    index.project_hash = typed_hash(b"project-roots-v1", nonempty.as_bytes());
    index.index_hash = index
        .computed_index_hash_in(&capture.blobs().resources())
        .unwrap();
    let restored = Document::from_project(index, s.sources.clone()).unwrap();
    assert_eq!(
        restored.project_hash().unwrap(),
        typed_hash(b"project-roots-v1", nonempty.as_bytes())
    );
    assert_eq!(
        restored
            .capture_project()
            .unwrap()
            .history()
            .next()
            .unwrap()
            .committed_at_ms(),
        1234
    );
    let tiny = limits::Resources::new(1, 16 << 20, 1, 1).unwrap();
    assert!(canonical_bytes_in(&st_literal_overlay(), &tiny).is_err());
    assert_eq!(tiny.cpu.used(), 0);
    assert_eq!(tiny.scratch.used(), 0);
}
fn st_literal_overlay() -> TileOverlay {
    TileOverlay(std::collections::BTreeMap::from([
        (TileCoord { x: 7, y: 2, mip: 0 }, ContentHash([0; 32])),
        (TileCoord { x: 8, y: 2, mip: 0 }, ContentHash([1; 32])),
    ]))
}

#[test]
fn overlay_serialization_preparation_is_borrowed_and_output_is_admitted() {
    let overlay = st_literal_overlay();
    let expected = br#"[[{"mip":0,"x":7,"y":2},"0000000000000000000000000000000000000000000000000000000000000000"],[{"mip":0,"x":8,"y":2},"0101010101010101010101010101010101010101010101010101010101010101"]]"#;
    let resources = limits::Resources::new(4096, 1 << 20, 1, 1).unwrap();
    let bytes = canonical_bytes_in(&overlay, &resources).unwrap();
    assert_eq!(&*bytes, expected);
    assert!(resources.cpu.used() >= expected.len());
    assert_eq!(resources.scratch.used(), 0);
    drop(bytes);
    assert_eq!(resources.cpu.used(), 0);
    let no_scratch = limits::Resources::new(4096, 1, 1, 1).unwrap();
    assert!(canonical_bytes_in(&overlay, &no_scratch).is_err());
    assert_eq!(no_scratch.cpu.used(), 0);
    assert_eq!(no_scratch.scratch.used(), 0);
}
#[test]
fn readers_and_shared_owners_survive_collection_and_release_last() {
    let resources = limits::Resources::new(8 * 1_048_576, 8 * 1_048_576, 1_048_576, 1024).unwrap();
    let store = MemoryBlobStore::with_resources(resources.clone(), 1024 * 1024, 0, None).unwrap();
    let bytes = [42; 8192];
    let hash = put(&store, BlobKind::Original, &bytes);
    let mut a = store.open(hash).unwrap();
    let mut b = store.open(hash).unwrap();
    a.seek(SeekFrom::Start(5)).unwrap();
    assert_eq!(b.stream_position().unwrap(), 0);
    store.collect(&[]).unwrap();
    assert!(resources.cpu.used() >= bytes.len());
    let mut out = vec![];
    b.read_to_end(&mut out).unwrap();
    assert_eq!(out, bytes);
    drop(a);
    drop(b);
    store.collect(&[]).unwrap();
    drop(store);
    assert_eq!(resources.cpu.used(), 0);
    let reservation = resources.cpu.reserve(64).unwrap();
    let frame = LinearFrame::new(2, 2, vec![0.; 16], &ResourceLimits::default())
        .unwrap()
        .with_reservation(reservation)
        .unwrap();
    let alias = frame.clone();
    drop(frame);
    assert_eq!(resources.cpu.used(), 64);
    drop(alias);
    assert_eq!(resources.cpu.used(), 0);
}
#[test]
fn allocation_guard_cannot_be_replaced_and_covers_preexisting_alias_capacity() {
    let a = limits::ResourcePool::new(8192).unwrap();
    let b = limits::ResourcePool::new(8192).unwrap();
    let mut values = Vec::with_capacity(1024);
    values.resize(16, 0.);
    let capacity = values.capacity() * 4;
    let frame = LinearFrame::new(2, 2, values, &ResourceLimits::default()).unwrap();
    let old_alias = frame.clone();
    assert!(frame
        .clone()
        .with_reservation(a.reserve(64).unwrap())
        .is_err());
    assert_eq!(a.used(), 0);
    let frame = frame
        .with_reservation(a.reserve(capacity).unwrap())
        .unwrap();
    for case in 0..3 {
        let replacement = match case {
            0 => a.reserve(0).unwrap(),
            1 => a.reserve(capacity).unwrap(),
            _ => b.reserve(capacity).unwrap(),
        };
        assert!(frame.clone().with_reservation(replacement).is_err());
        assert_eq!(a.used(), capacity);
        assert_eq!(b.used(), 0);
    }
    drop(frame);
    assert_eq!(a.used(), capacity);
    drop(old_alias);
    assert_eq!(a.used(), 0);
}

#[test]
fn malformed_layer_map_identity_rejects_and_metadata_charge_has_structural_lower_bound() {
    let (d, _) = doc(1, 1);
    let snapshot = d.snapshot();
    let mut input = serde_json::to_value(&*snapshot.state).unwrap();
    let key = serde_json::to_value(snapshot.state.roots()[0])
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned();
    input["layers"][&key]["id"] = serde_json::json!("00000000-0000-4000-8000-000000000077");
    // Include a self-referencing group: identity validation must precede traversal.
    input["layers"][&key]["kind"] = serde_json::json!({"Group":{"children":[key]}});
    let malformed: DocumentState = serde_json::from_value(input).unwrap();
    assert!(Document::new(
        malformed,
        snapshot.sources.clone(),
        HistoryLimits::default()
    )
    .is_err());
    let mut metadata = Metadata::default();
    for i in 0..10_000 {
        let mut key = String::with_capacity(64);
        key.push_str(&format!("{i:05}"));
        let mut value = String::with_capacity(128);
        value.push('x');
        metadata.fields.insert(key, value);
    }
    let mut lower = metadata
        .fields
        .iter()
        .map(|(k, v)| 2 * std::mem::size_of::<String>() + k.capacity() + v.capacity())
        .sum::<usize>();
    let resources = snapshot.sources.blobs().resources();
    let before = resources.cpu.used();
    let mut layer = snapshot
        .state
        .layer(snapshot.state.roots()[0])
        .unwrap()
        .clone();
    layer.name = String::with_capacity(4096);
    layer.name.push_str("retained capacity");
    lower += layer.name.capacity();
    if let LayerKind::Raster { ops, .. } = &mut layer.kind {
        *ops = Vec::with_capacity(8192);
        ops.push(Operation::new(OperationKind::Exposure { ev: 0. }).unwrap());
        lower += ops.capacity() * std::mem::size_of::<Operation>();
    }
    let mut roots = Vec::with_capacity(1024);
    roots.push(layer.id);
    lower += roots.capacity() * std::mem::size_of::<LayerId>();
    let state = DocumentState::new(
        snapshot.state.canvas().clone(),
        roots,
        vec![layer],
        None,
        ProfileSet::default(),
        metadata,
        &snapshot.sources,
    )
    .unwrap();
    assert!(resources.cpu.used() >= before + lower);
    assert!(state.retained_bytes().unwrap() >= lower);
    let detached = Arc::new(state);
    drop(d);
    drop(snapshot);
    assert!(resources.cpu.used() >= lower);
    drop(detached);
    assert_eq!(resources.cpu.used(), 0);
}

#[test]
fn capture_roundtrip_preserves_every_page_and_late_save_baselines() {
    let (mut d, store) = doc(257, 3);
    let named = d.name_snapshot(d.revision(), "original".into()).unwrap();
    d.apply(d.revision(), edit(&d, 1.)).unwrap();
    d.name_snapshot(d.revision(), "bright".into()).unwrap();
    d.apply(d.revision(), edit(&d, 2.)).unwrap();
    d.undo().unwrap();
    let capture = d.capture_project().unwrap();
    let bytes = serde_json::to_vec(&capture).unwrap();
    let index: ProjectIndex = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(index.cursor, 3);
    assert_eq!(index.history.len(), 4);
    assert!(index.current.names.contains_key(&named));
    assert!(index
        .history
        .iter()
        .all(|e| e.committed_at_ms <= 253402300799999 && e.committed_at_ms > 0));
    let before = d.snapshot();
    let tx = d.begin(d.revision(), "preview".into()).unwrap();
    d.update(tx, edit(&d, 3.)).unwrap();
    assert_eq!(
        serde_json::to_vec(&d.capture_project().unwrap()).unwrap(),
        bytes
    );
    d.abort(tx).unwrap();
    d.apply(d.revision(), edit(&d, 4.)).unwrap();
    d.acknowledge_saved(&capture).unwrap();
    assert!(d.document_dirty());
    assert!(d.project_dirty().unwrap());
    store.collect(&[]).unwrap();
    for root in capture.roots() {
        assert!(capture.blobs().open(root.blob()).is_ok());
        for hash in root.blob_roots() {
            assert!(capture.blobs().open(*hash).is_ok());
        }
        for record in root.sources().records() {
            for hash in record.blob_roots() {
                assert!(capture.blobs().open(hash).is_ok());
            }
        }
    }
    let mut records = std::collections::BTreeMap::new();
    for root in capture.roots() {
        for record in root.sources().records() {
            let decoded: SourceRecord =
                serde_json::from_slice(&serde_json::to_vec(record).unwrap()).unwrap();
            assert_eq!(decoded.id(), record.id());
            records.entry(decoded.id()).or_insert(decoded);
        }
    }
    let reloaded =
        Arc::new(SourceStore::new(records.into_values().collect(), store.shared()).unwrap());
    let mut restored = Document::from_project(index, reloaded.clone()).unwrap();
    assert_eq!(restored.snapshot().document, before.document);
    assert_eq!(restored.snapshot().state_id, before.state_id);
    assert_eq!(restored.revision(), before.revision);
    assert_eq!(restored.generation(), capture.generation());
    assert!(!restored.document_dirty());
    assert!(!restored.project_dirty().unwrap());
    assert_eq!(
        serde_json::to_vec(&restored.capture_project().unwrap()).unwrap(),
        bytes
    );
    restored.redo().unwrap();
    restored.undo().unwrap();
    assert_eq!(restored.snapshot().state_id, before.state_id);
    let mut malformed = serde_json::from_slice::<serde_json::Value>(&bytes).unwrap();
    malformed["document"] = serde_json::json!("00000000-0000-0000-0000-000000000000");
    assert!(serde_json::from_value::<ProjectIndex>(malformed).is_err());
    for case in 0..10 {
        let mut bad: ProjectIndex = serde_json::from_slice(&bytes).unwrap();
        match case {
            0 => bad.cursor = bad.history.len() + 1,
            1 => bad.history[1].id = bad.history[0].id,
            2 => bad.current.root.state = StateId(ContentHash([99; 32])),
            3 => bad.current.root.blob = ContentHash([99; 32]),
            4 => bad.history[0].committed_at_ms = 253402300800000,
            5 => bad.current.names.first_entry().unwrap().get_mut().label = "tampered".into(),
            6 => bad.history[1].before.names.clear(),
            7 => bad.current.root.sources.clear(),
            8 => bad.project_hash = ContentHash([99; 32]),
            _ => {
                bad.generation += 1;
                bad.revision = Revision(bad.generation);
            }
        }
        bad.index_hash = bad.computed_index_hash_in(&store.resources()).unwrap();
        assert!(
            Document::from_project(bad, reloaded.clone()).is_err(),
            "case {case}"
        );
    }
}
struct OwnedDirectory(std::path::PathBuf);
impl Drop for OwnedDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
#[test]
fn independent_100mp_layered_shared_pool_and_exact_retained_hashes() {
    let resources =
        limits::Resources::new(12 * 1_048_576, 32 * 1_048_576, 8 * 1_048_576, 1024).unwrap();
    let store = MemoryBlobStore::spill_in(
        &std::env::temp_dir(),
        3 * 1_048_576,
        128 * 1_048_576,
        resources.clone(),
    )
    .unwrap();
    let _directory = OwnedDirectory(store.directory().unwrap());
    let mut index = vec![];
    let mut expected = std::collections::BTreeMap::new();
    for y in 0..40 {
        for x in 0..40 {
            let w = (10000 - x * 256).min(256);
            let h = (10000 - y * 256).min(256);
            let v = ((x * 7 + y * 13) % 32) as f32 / 32.;
            let bytes = tile_bytes(w, h, |_, _| [-v, 2. + v, 0.25, 0.5]);
            let hash = put(&store, BlobKind::LinearPixels, &bytes);
            assert_eq!(hash, raw_hash(&bytes));
            index.push(TileEntry {
                coord: TileCoord { x, y, mip: 0 },
                hash,
                width: w as u16,
                height: h as u16,
                channels: 4,
                byte_length: bytes.len() as u32,
            });
            expected.insert(TileCoord { x, y, mip: 0 }, hash);
        }
    }
    let r = SourceRecord::new(
        None,
        10000,
        10000,
        4,
        index,
        "T012 independent 100MP".into(),
    )
    .unwrap();
    let source = r.id();
    let sources = Arc::new(SourceStore::new(vec![r], store.shared()).unwrap());
    let bottom = Layer::raster("bottom".into(), source);
    let mut top = Layer::raster("top".into(), source);
    top.opacity = 0.5;
    let st = DocumentState::new(
        CanvasSpec::new(10000, 10000).unwrap(),
        vec![bottom.id, top.id],
        vec![bottom, top],
        None,
        ProfileSet::default(),
        Metadata::default(),
        &sources,
    )
    .unwrap();
    let mut d = Document::new(st, sources, HistoryLimits::default()).unwrap();
    let old = d.snapshot();
    let named = d
        .name_snapshot(d.revision(), "100MP retained".into())
        .unwrap();
    d.apply(d.revision(), edit(&d, 1.)).unwrap();
    d.undo().unwrap();
    assert_eq!(d.snapshot().state_id, old.state_id);
    d.restore_snapshot(d.revision(), named).unwrap();
    let before_capture = resources.cpu.used();
    let capture = d.capture_project().unwrap();
    assert!(resources.cpu.used() - before_capture < 65536);
    serde_json::to_writer(std::io::sink(), &capture).unwrap();
    let reclaimed = store.collect(&[]).unwrap();
    println!("T012 collection reclaimed {reclaimed} abandoned state page(s); every live tile is checked below");
    let renderer = Renderer::new(
        RendererConfig {
            threads: 1,
            preference: BackendPreference::Cpu,
            cpu_resident: 8 * 1_048_576,
            ..Default::default()
        },
        store.shared(),
        None,
    )
    .unwrap();
    let mut request = req(&d, 0);
    request.roi = RectI {
        x: 9984,
        y: 9984,
        width: 16,
        height: 16,
    };
    let result = renderer.submit(request).unwrap().wait().unwrap();
    let v = ((39 * 7 + 39 * 13) % 32) as f32 / 32.;
    let tile = &result.pixels.tiles[0].1;
    for y in 0..16 {
        for x in 0..16 {
            let p = tile.sample(x, y);
            for (a, e) in p.iter().zip([-v, 2. + v, 0.25, 0.625]) {
                assert!((*a - e).abs() < 1e-6);
            }
        }
    }
    for e in old.sources.record(source).unwrap().tiles().iter() {
        let hash = expected[&e.coord];
        assert_eq!(e.hash, hash);
        let mut b = vec![];
        store.open(e.hash).unwrap().read_to_end(&mut b).unwrap();
        assert_eq!(raw_hash(&b), hash);
    }
    assert!(store.resident_bytes() <= 3 * 1_048_576);
    assert!(resources.cpu.peak() <= 12 * 1_048_576);
    assert!(resources.cpu.used() > store.resident_bytes());
    assert!(renderer.resident_peak() <= 8 * 1_048_576);
    println!("T012 100MP: tiles=1600 shared_cpu_used={} shared_cpu_peak={} source_resident={} spill={} renderer_peak={}",resources.cpu.used(),resources.cpu.peak(),store.resident_bytes(),store.spill_bytes(),renderer.resident_peak());
    drop(result);
    drop(renderer);
    drop(old);
    drop(d);
    store.collect(&[]).unwrap();
    assert!(resources.cpu.used() > 0);
    let mut captured_hashes = std::collections::BTreeSet::new();
    for root in capture.roots() {
        assert!(capture.blobs().open(root.blob()).is_ok());
        for record in root.sources().records() {
            for entry in record.tiles() {
                assert_eq!(entry.hash, expected[&entry.coord]);
                // Capture roots deliberately repeat source registries and this
                // formula image repeats tile content. Verify each coordinate,
                // then verify each authoritative content object once.
                if captured_hashes.insert(entry.hash) {
                    assert!(capture.blobs().open(entry.hash).is_ok());
                }
            }
        }
    }
    assert_eq!(captured_hashes, expected.values().copied().collect());
    drop(capture);
    drop(store);
    assert_eq!(resources.cpu.used(), 0);
    assert_eq!(resources.scratch.used(), 0);
    println!("T012 100MP: all shared CPU/scratch charges zero after last owner");
}
#[test]
fn durable_spill_reopen_integrity_quota_and_failed_input_publication() {
    use std::os::unix::fs::PermissionsExt;
    let store = MemoryBlobStore::spill(&std::env::temp_dir(), 32, 65536).unwrap();
    let directory = OwnedDirectory(store.directory().unwrap());
    assert_eq!(
        std::fs::metadata(&directory.0)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    let a = put(&store, BlobKind::Original, &[1; 4096]);
    let b = put(&store, BlobKind::Original, &[2; 4096]);
    let lease = store.pin(&[a]).unwrap();
    store.flush().unwrap();
    assert_eq!(store.collect(&[b]).unwrap(), 0);
    drop(lease);
    struct Broken(bool);
    impl Read for Broken {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            if self.0 {
                return Err(std::io::ErrorKind::Other.into());
            }
            self.0 = true;
            b[..4].fill(9);
            Ok(4)
        }
    }
    let disk = store.disk_bytes();
    assert!(store
        .put(
            BlobKind::Original,
            &mut Broken(false),
            8192,
            &CancelToken::default()
        )
        .is_err());
    assert_eq!(store.disk_bytes(), disk);
    assert!(store.open(a).is_ok());
    drop(store);
    let reopened = MemoryBlobStore::reopen(&directory.0, 32, 65536).unwrap();
    let mut bytes = vec![];
    reopened.open(a).unwrap().read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, [1; 4096]);
    assert_eq!(reopened.collect(&[b]).unwrap(), 1);
    assert!(reopened.open(a).is_err());
    drop(reopened);
    let name: String = b.0.iter().map(|v| format!("{v:02x}")).collect();
    std::fs::write(directory.0.join(name), [7; 4096]).unwrap();
    assert!(matches!(
        MemoryBlobStore::reopen(&directory.0, 32, 65536),
        Err(CoreError::StorageFailure(StorageError::Corrupt))
    ));
    let small = MemoryBlobStore::spill(&std::env::temp_dir(), 32, 64).unwrap();
    let _small_dir = OwnedDirectory(small.directory().unwrap());
    let hash = put(&small, BlobKind::Original, &[5; 32]);
    assert!(matches!(
        small.flush(),
        Err(CoreError::ResourceLimit(LimitKind::Spill))
    ));
    let mut bytes = vec![];
    small.open(hash).unwrap().read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, [5; 32]);
    assert_eq!(small.disk_bytes(), 0);
}
fn text_spec(source: SourceId) -> TextSpec {
    TextSpec {
        text: "é editor".into(),
        runs: vec![TextRun {
            start: 0,
            end: 9,
            family: "DejaVu Sans".into(),
            style: "Book".into(),
            weight: 400,
            stretch: 1.,
            size_px: 12.,
            colour: [-0.25, 2., 0.5, 0.75],
            language: "fr".into(),
            direction: TextDirection::LeftToRight,
            font: FontIdentity {
                postscript_name: "DejaVuSans".into(),
                file_hash: Some(ContentHash([17; 32])),
            },
        }],
        alignment: TextAlignment::Center,
        line_spacing: 1.2,
        layout_width: 1.,
        transform: Homography::default(),
        engine: "fixture".into(),
        engine_version: "1".into(),
        fallback_hash: source.0,
    }
}
#[test]
fn complete_layer_containers_text_profile_metadata_and_binding_bounds() {
    let (d, store) = doc(1, 1);
    let s = d.snapshot();
    let source = s.state.source();
    let mut raster = s.state.layer(s.state.roots()[0]).unwrap().clone();
    raster.opacity = 0.25;
    let mut text = Layer::raster("text".into(), source);
    let spec = text_spec(source);
    spec.validate().unwrap();
    text.kind = LayerKind::Text {
        spec: spec.clone(),
        fallback: source,
    };
    let mut adjustment = Layer::raster("adjustment".into(), source);
    adjustment.kind = LayerKind::Adjustment {
        ops: vec![Operation::new(OperationKind::Exposure { ev: -0.5 }).unwrap()],
    };
    let mut group = Layer::raster("group".into(), source);
    group.kind = LayerKind::Group {
        children: vec![raster.id, adjustment.id, text.id],
    };
    let layers = vec![raster, adjustment, text.clone(), group.clone()];
    let st = state(&s, vec![group.id], layers.clone()).unwrap();
    for l in &layers {
        assert_eq!(
            serde_json::to_value(st.layer(l.id).unwrap()).unwrap(),
            serde_json::to_value(l).unwrap()
        );
    }
    for bad in 0..5 {
        let mut spec = spec.clone();
        match bad {
            0 => spec.runs[0].end = 1,
            1 => spec.runs[0].size_px = f32::NAN,
            2 => spec.engine = "x".repeat(257),
            3 => spec.text = "x".repeat(1024 * 1024 + 1),
            _ => spec.runs[0].colour[3] = 1.1,
        }
        assert!(spec.validate().is_err());
    }
    let mut wrong = text.clone();
    if let LayerKind::Text { spec, .. } = &mut wrong.kind {
        spec.fallback_hash = ContentHash([42; 32]);
    }
    assert!(state(&s, vec![wrong.id], vec![wrong]).is_err());
    let mut document = Document::new(st, s.sources.clone(), HistoryLimits::default()).unwrap();
    let before = document.project_hash().unwrap();
    assert!(document
        .apply(
            document.revision(),
            EditCommand::SetText {
                layer: text.id,
                text: spec.clone(),
                fallback: source
            }
        )
        .is_err());
    assert_eq!(document.project_hash().unwrap(), before);
    let mut forged = s.clone();
    forged.document = DocumentId::new();
    assert!(dependency_plan(RenderRequest {
        snapshot: forged,
        ..req(&d, 0)
    })
    .is_err());
    let mut forged = s.clone();
    forged.revision = Revision(5);
    assert!(dependency_plan(RenderRequest {
        snapshot: forged,
        ..req(&d, 0)
    })
    .is_err());
    assert!(prepare_text(
        &document.snapshot(),
        text.id,
        &spec,
        None,
        &ResourceLimits::default(),
        &CancelToken::default()
    )
    .is_err());
    let invalid_profile = put(&store, BlobKind::Original, &[0; 128]);
    let profile = ProfileSet {
        input: Some(invalid_profile),
        ..Default::default()
    };
    assert!(DocumentState::new(
        CanvasSpec::new(1, 1).unwrap(),
        vec![text.id],
        vec![text.clone()],
        None,
        profile,
        Metadata::default(),
        &s.sources
    )
    .is_err());
    let mut metadata = Metadata::default();
    metadata.fields.insert("k".repeat(4097), "v".into());
    assert!(DocumentState::new(
        CanvasSpec::new(1, 1).unwrap(),
        vec![text.id],
        vec![text.clone()],
        None,
        ProfileSet::default(),
        metadata,
        &s.sources
    )
    .is_err());
    let mask = MaskRef {
        source,
        mask_to_owner: Homography::default(),
        enabled: true,
    };
    assert!(DocumentState::new(
        CanvasSpec::new(1, 1).unwrap(),
        vec![text.id],
        vec![text],
        Some(mask),
        ProfileSet::default(),
        Metadata::default(),
        &s.sources
    )
    .is_err());
}
#[test]
fn source_staging_churn_reclaims_abandoned_records_but_pins_snapshots() {
    let (mut d, store) = doc(1, 1);
    let original = d.snapshot();
    let before = d.project_hash().unwrap();
    let mut previous = None;
    let mut retained = None;
    for i in 0..48 {
        let frame = LinearFrame::new(
            1,
            1,
            vec![i as f32, 2., 0.5, 1.],
            &ResourceLimits::default(),
        )
        .unwrap();
        let record = stage_frame(
            &frame,
            None,
            format!("staged {i}"),
            &store,
            &CancelToken::default(),
        )
        .unwrap();
        let id = record.id();
        d.install_source(record).unwrap();
        let current = d.snapshot();
        assert!(current.sources.record(id).is_ok());
        if let Some(old) = previous {
            assert!(
                current.sources.record(old).is_err(),
                "abandoned staging record must leave registry"
            );
        }
        if i == 20 {
            retained = Some((current.clone(), id));
        }
        previous = Some(id);
        store.collect(&[]).unwrap();
    }
    assert_eq!(d.project_hash().unwrap(), before);
    assert_eq!(d.revision(), Revision(0));
    let (retained, id) = retained.unwrap();
    let t = retained
        .sources
        .tile(
            id,
            TileCoord { x: 0, y: 0, mip: 0 },
            &CancelToken::default(),
        )
        .unwrap();
    assert_eq!(t.sample(0, 0), [20., 2., 0.5, 1.]);
    assert_eq!(
        original
            .sources
            .tile(
                original.state.source(),
                TileCoord { x: 0, y: 0, mip: 0 },
                &CancelToken::default()
            )
            .unwrap()
            .sample(0, 0),
        pixel(0, 0)
    );
    let entries: Vec<_> = retained
        .sources
        .record(id)
        .unwrap()
        .tiles()
        .iter()
        .map(|t| t.hash)
        .collect();
    drop(t);
    drop(retained);
    store.collect(&[]).unwrap();
    for h in entries {
        assert!(store.open(h).is_err());
    }
}
#[test]
fn cow_patch_keeps_archival_snapshot_and_rejects_stale_preimage() {
    let (mut d, store) = doc(257, 3);
    let old = d.snapshot();
    let layer = old.state.roots()[0];
    let bytes = tile_bytes(1, 3, |_, _| [-8., 16., 0.75, 0.25]);
    let hash = put(&store, BlobKind::LinearPixels, &bytes);
    let patch = TilePatch {
        base: old.state_id,
        tiles: [(TileCoord { x: 1, y: 0, mip: 0 }, hash)]
            .into_iter()
            .collect(),
    };
    d.apply(
        d.revision(),
        EditCommand::PaintTiles {
            layer,
            before: TileOverlay::default().hash(),
            patch,
        },
    )
    .unwrap();
    let renderer = Renderer::cpu(ResourceLimits::default());
    let a = renderer.render(&old, &CancelToken::default()).unwrap();
    let b = renderer
        .render(&d.snapshot(), &CancelToken::default())
        .unwrap();
    for y in 0..3 {
        let at = ((y * 257 + 256) * 4) as usize;
        assert_eq!(&a.pixels()[at..at + 4], pixel(256, y));
        assert_eq!(&b.pixels()[at..at + 4], [-8., 16., 0.75, 0.25]);
    }
    let before = d.project_hash().unwrap();
    assert!(d
        .apply(
            d.revision(),
            EditCommand::PaintTiles {
                layer,
                before: TileOverlay::default().hash(),
                patch: TilePatch {
                    base: d.snapshot().state_id,
                    tiles: Default::default()
                }
            }
        )
        .is_err());
    assert_eq!(d.project_hash().unwrap(), before);
    d.undo().unwrap();
    assert_eq!(d.snapshot().state_id, old.state_id);
}
#[test]
fn history_spills_and_undo_snapshot_roots_remain_readable() {
    let resources = limits::Resources::new(8 * 1_048_576, 32 * 1_048_576, 1_048_576, 1024).unwrap();
    let store = MemoryBlobStore::spill_in(
        &std::env::temp_dir(),
        2048,
        8 * 1_048_576,
        resources.clone(),
    )
    .unwrap();
    let _directory = OwnedDirectory(store.directory().unwrap());
    let frame =
        LinearFrame::new(1, 1, vec![0.25, 0.5, 1., 1.], &ResourceLimits::default()).unwrap();
    let record = stage_frame(
        &frame,
        None,
        "history".into(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    let id = record.id();
    let sources = Arc::new(SourceStore::new(vec![record], store.shared()).unwrap());
    let mut d = Document::new(
        DocumentState::from_source(id, &sources).unwrap(),
        sources,
        HistoryLimits::default(),
    )
    .unwrap();
    let original = d.snapshot();
    let name = d
        .name_snapshot(d.revision(), "before history spill".into())
        .unwrap();
    let mut roots = vec![d.snapshot().state_id];
    for i in 0..16 {
        let mut fields = std::collections::BTreeMap::new();
        fields.insert("comment".into(), format!("{i:04}{}", "x".repeat(8192)));
        d.apply(
            d.revision(),
            EditCommand::SetMetadata {
                patch: Metadata {
                    fields,
                    ..Default::default()
                },
            },
        )
        .unwrap();
        roots.push(d.snapshot().state_id);
    }
    assert!(store.spill_bytes() > 16 * 8192);
    assert!(store.resident_bytes() <= 2048);
    for expected in roots[..16].iter().rev() {
        d.undo().unwrap();
        assert_eq!(&d.snapshot().state_id, expected);
    }
    for expected in &roots[1..] {
        d.redo().unwrap();
        assert_eq!(&d.snapshot().state_id, expected);
    }
    d.restore_snapshot(d.revision(), name).unwrap();
    assert_eq!(d.snapshot().state_id, original.state_id);
    store.collect(&[]).unwrap();
    assert!(Renderer::cpu(ResourceLimits::default())
        .render(&d.snapshot(), &CancelToken::default())
        .is_ok());
    drop(original);
    drop(d);
    drop(store);
    assert_eq!(resources.cpu.used(), 0);
}
#[test]
fn source_mips_at_odd_edges_match_area_reference_and_preserve_archival_zero_bits() {
    let (d, _store) = doc(513, 7);
    let s = d.snapshot();
    for mip in [1, 2, 3] {
        let scale = 1u32 << mip;
        let width = 513u32.div_ceil(scale);
        let height = 7u32.div_ceil(scale);
        for tx in 0..width.div_ceil(256) {
            let t = s
                .sources
                .tile(
                    s.state.source(),
                    TileCoord { x: tx, y: 0, mip },
                    &CancelToken::default(),
                )
                .unwrap();
            for y in 0..height {
                for x in 0..t.width() {
                    let xx = (tx * 256 + x) * scale;
                    let yy = y * scale;
                    let mut sums = [0f64; 4];
                    let mut count = 0.;
                    for py in yy..(yy + scale).min(7) {
                        for px in xx..(xx + scale).min(513) {
                            let p = pixel(px, py);
                            for c in 0..3 {
                                sums[c] += p[c] as f64 * p[3] as f64;
                            }
                            sums[3] += p[3] as f64;
                            count += 1.;
                        }
                    }
                    let p = t.sample(x, y);
                    assert!((p[3] as f64 - sums[3] / count).abs() < 7e-8);
                    for c in 0..3 {
                        let expected = if sums[3] / count > 1e-8 {
                            sums[c] / sums[3]
                        } else {
                            0.
                        };
                        assert!((p[c] as f64 - expected).abs() < 3e-6);
                    }
                }
            }
        }
    }
    let bytes = tile_bytes(1, 1, |_, _| [-0., -3., 16., 0.]);
    let t = LinearTile::decode(&bytes, &ResourceLimits::default()).unwrap();
    assert_eq!(t.encode(), bytes);
    assert_eq!(t.sample(0, 0)[0].to_bits(), (-0f32).to_bits());
    assert_ne!(
        raw_hash(&bytes),
        raw_hash(&tile_bytes(1, 1, |_, _| [0., -3., 16., 0.]))
    );
}
#[test]
fn canvas_origin_rotation_resize_and_adjustment_identity_are_atomic() {
    let (d, _store) = doc(8, 4);
    let s = d.snapshot();
    let raster = s.state.layer(s.state.roots()[0]).unwrap().clone();
    let id = raster.id;
    let mut adjustment = Layer::raster("backdrop".into(), s.state.source());
    let aid = adjustment.id;
    adjustment.kind = LayerKind::Adjustment { ops: vec![] };
    let st = state(&s, vec![id, aid], vec![raster, adjustment]).unwrap();
    let mut d = Document::new(st, s.sources.clone(), HistoryLimits::default()).unwrap();
    let base = d.snapshot().state_id;
    d.apply(
        d.revision(),
        EditCommand::SetCanvas {
            geometry: CanvasEdit::CropAt {
                canvas: CanvasSpec::new(4, 2).unwrap(),
                x: 3,
                y: 1,
            },
        },
    )
    .unwrap();
    assert_eq!(
        d.snapshot().state.layer(id).unwrap().transform.matrix(),
        &[1., 0., -3., 0., 1., -1., 0., 0., 1.]
    );
    assert_eq!(
        d.snapshot().state.layer(aid).unwrap().transform,
        Homography::default()
    );
    d.undo().unwrap();
    assert_eq!(d.snapshot().state_id, base);
    d.apply(
        d.revision(),
        EditCommand::SetCanvas {
            geometry: CanvasEdit::Rotate { quarter_turns: 1 },
        },
    )
    .unwrap();
    assert_eq!(
        (
            d.snapshot().state.canvas().width,
            d.snapshot().state.canvas().height
        ),
        (4, 8)
    );
    assert_eq!(
        d.snapshot().state.layer(id).unwrap().transform.matrix(),
        &[0., -1., 4., 1., 0., 0., 0., 0., 1.]
    );
    assert_eq!(
        d.snapshot().state.layer(aid).unwrap().transform,
        Homography::default()
    );
    d.undo().unwrap();
    d.apply(
        d.revision(),
        EditCommand::SetCanvas {
            geometry: CanvasEdit::Resize {
                canvas: CanvasSpec::new(16, 12).unwrap(),
            },
        },
    )
    .unwrap();
    assert_eq!(
        d.snapshot().state.layer(id).unwrap().transform.matrix(),
        &[2., 0., 0., 0., 3., 0., 0., 0., 1.]
    );
    assert_eq!(
        d.snapshot().state.layer(aid).unwrap().transform,
        Homography::default()
    );
    let before = d.project_hash().unwrap();
    assert!(d
        .apply(
            d.revision(),
            EditCommand::SetCanvas {
                geometry: CanvasEdit::CropAt {
                    canvas: CanvasSpec::new(16, 12).unwrap(),
                    x: 1,
                    y: 0
                }
            }
        )
        .is_err());
    assert_eq!(d.project_hash().unwrap(), before);
}
#[test]
fn prepared_merge_is_bound_to_exact_pixels_document_and_revision() {
    let (mut d, store) = doc(1, 1);
    let layer = d.snapshot().state.roots()[0];
    let original = d.snapshot();
    let wrong = stage_frame(
        &LinearFrame::new(1, 1, vec![9., 8., 7., 1.], &ResourceLimits::default()).unwrap(),
        None,
        "wrong merge".into(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    let wrongid = wrong.id();
    d.install_source(wrong).unwrap();
    assert!(matches!(
        PreparedMerge::new(&d.snapshot(), vec![layer], wrongid),
        Err(CoreError::StalePreimage)
    ));
    let prepared =
        PreparedMerge::new(&d.snapshot(), vec![layer], d.snapshot().state.source()).unwrap();
    let mut forged = d.snapshot();
    forged.state_id = StateId(ContentHash([41; 32]));
    assert!(PreparedMerge::new(&forged, vec![layer], forged.state.source()).is_err());
    d.apply(d.revision(), edit(&d, 1.)).unwrap();
    let before = d.project_hash().unwrap();
    assert!(matches!(
        d.apply(
            d.revision(),
            EditCommand::Merge {
                layers: vec![layer],
                rendered: prepared
            }
        ),
        Err(CoreError::StalePreimage)
    ));
    assert_eq!(d.project_hash().unwrap(), before);
    d.undo().unwrap();
    let prepared =
        PreparedMerge::new(&d.snapshot(), vec![layer], d.snapshot().state.source()).unwrap();
    let mut other = Document::new(
        DocumentState::from_source(original.state.source(), &original.sources).unwrap(),
        original.sources.clone(),
        HistoryLimits::default(),
    )
    .unwrap();
    assert!(other
        .apply(
            other.revision(),
            EditCommand::Merge {
                layers: vec![layer],
                rendered: prepared
            }
        )
        .is_err());
}
#[test]
fn scoped_real_index_io_failure_publishes_no_new_root_and_retry_reopens() {
    let store = MemoryBlobStore::spill(&std::env::temp_dir(), 8192, 65536).unwrap();
    let directory = OwnedDirectory(store.directory().unwrap());
    let a = put(&store, BlobKind::Original, &[1; 32]);
    store.flush().unwrap();
    let b = put(&store, BlobKind::Original, &[2; 32]);
    let index = directory.0.join("index.json");
    let saved = directory.0.join("saved-index");
    let prior = std::fs::read(&index).unwrap();
    let disk = store.disk_bytes();
    std::fs::rename(&index, &saved).unwrap();
    std::fs::create_dir(&index).unwrap();
    assert!(matches!(
        store.flush(),
        Err(CoreError::StorageFailure(StorageError::Io))
    ));
    assert_eq!(store.disk_bytes(), disk);
    assert_eq!(std::fs::read(&saved).unwrap(), prior);
    let bname: String = b.0.iter().map(|v| format!("{v:02x}")).collect();
    assert!(
        !directory.0.join(bname).exists(),
        "failed index publication cleans the unreferenced new payload"
    );
    std::fs::remove_dir(&index).unwrap();
    std::fs::rename(&saved, &index).unwrap();
    for (hash, expected) in [(a, [1; 32]), (b, [2; 32])] {
        let mut bytes = vec![];
        store.open(hash).unwrap().read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, expected);
    }
    store.flush().unwrap();
    drop(store);
    let reopened = MemoryBlobStore::reopen(&directory.0, 8192, 65536).unwrap();
    for hash in [a, b] {
        assert!(reopened.open(hash).is_ok());
    }
}
#[test]
fn every_operation_rejects_out_of_contract_parameters_and_nonfinite_values() {
    let invalid = vec![
        OperationKind::Exposure { ev: 20.1 },
        OperationKind::Brightness { amount: 1.1 },
        OperationKind::Contrast { gain: -0.1 },
        OperationKind::Gamma { gamma: 10.1 },
        OperationKind::ShadowHighlight {
            shadow_ev: 2.1,
            highlight_ev: 0.,
        },
        OperationKind::BlackWhite {
            black: 0.,
            white: 0.,
        },
        OperationKind::TemperatureTint {
            kelvin: 6500.,
            tint: 0.11,
            baseline_kelvin: 6500.,
            baseline_tint: 0.,
        },
        OperationKind::RgbGain {
            gains: [1., 1., 16.1],
        },
        OperationKind::HueSaturation {
            degrees: 180.1,
            saturation: 1.,
        },
        OperationKind::Vibrance { amount: -1.1 },
        OperationKind::Levels {
            channels: std::array::from_fn(|_| LevelChannel {
                input_black: 1.,
                input_white: 1.,
                ..Default::default()
            }),
        },
        OperationKind::Curves {
            scopes: Box::new(std::array::from_fn(|_| {
                std::array::from_fn(|_| Curve {
                    nodes: vec![[0.5, 0.], [0.5, 1.]],
                })
            })),
        },
        OperationKind::GaussianBlur { sigma_px: -1. },
        OperationKind::Unsharp {
            amount: 1.,
            sigma_px: 0.,
            threshold: 0.1,
        },
        OperationKind::BilateralDenoise {
            spatial_px: 1.,
            range: 0.,
            strength: 0.5,
        },
        OperationKind::Vignette {
            center: [0.5; 2],
            radii: [0.; 2],
            softness: 0.5,
            ev: -1.,
        },
        OperationKind::CubeLut {
            edge: 2,
            shaper: None,
            entries: vec![[0.; 3]; 7],
            min: [0.; 3],
            max: [1.; 3],
            domain: LutDomain::LinearWorking,
        },
        OperationKind::Resample {
            transform: serde_json::from_str("[0,0,0,0,0,0,0,0,0]").unwrap(),
            sampling: Sampling::Bilinear,
        },
    ];
    assert_eq!(invalid.len(), 18);
    for operation in invalid {
        assert!(
            operation.validate().is_err(),
            "{} must reject its invalid physical parameters",
            operation.tag()
        );
    }
    for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        for operation in [
            OperationKind::Exposure { ev: value },
            OperationKind::Gamma { gamma: value },
            OperationKind::GaussianBlur { sigma_px: value },
            OperationKind::RgbGain {
                gains: [value, 1., 1.],
            },
        ] {
            assert!(operation.validate().is_err());
        }
    }
}
#[test]
fn source_identity_binds_bounded_typed_provenance_and_real_header_extent() {
    let (d, store) = doc(1, 1);
    let s = d.snapshot();
    let record = s.sources.record(s.state.source()).unwrap();
    let identity = record.id();
    let mut provenance = record.typed_provenance().clone();
    provenance.warnings.push("independent warning".into());
    let changed = record.clone().with_provenance(provenance.clone()).unwrap();
    assert_ne!(identity, changed.id());
    assert_eq!(changed.tiles()[0].hash, record.tiles()[0].hash);
    for kind in 0..6 {
        let mut p = provenance.clone();
        match kind {
            0 => p.orientation = 0,
            1 => p.engine.clear(),
            2 => p.engine_version = "x".repeat(257),
            3 => p.warnings = vec!["w".into(); 65],
            4 => {
                p.decode = Some(DecodeSettings {
                    format: "RAW".into(),
                    version: 0,
                    parameters: vec![],
                })
            }
            _ => {
                p.decode = Some(DecodeSettings {
                    format: "RAW".into(),
                    version: 1,
                    parameters: vec![0; 65537],
                })
            }
        }
        assert!(record.clone().with_provenance(p).is_err());
    }
    provenance.input_profile = Some(ContentHash([88; 32]));
    let missing = record.clone().with_provenance(provenance).unwrap();
    assert!(SourceStore::new(vec![missing], store.shared()).is_err());
    let bytes = tile_bytes(2, 1, |_, _| [0., 0., 0., 1.]);
    let hash = put(&store, BlobKind::LinearPixels, &bytes);
    let wrong_extent = SourceRecord::new(
        None,
        1,
        2,
        4,
        vec![TileEntry {
            coord: TileCoord { x: 0, y: 0, mip: 0 },
            hash,
            width: 1,
            height: 2,
            channels: 4,
            byte_length: 48,
        }],
        "wrong extent".into(),
    )
    .unwrap();
    assert!(SourceStore::new(vec![wrong_extent], store.shared()).is_err());
    let mut entry = record.tiles()[0].clone();
    entry.coord.mip = 1;
    assert!(SourceRecord::new(
        None,
        1,
        1,
        4,
        vec![entry],
        "invalid authoritative mip".into()
    )
    .is_err());
}
