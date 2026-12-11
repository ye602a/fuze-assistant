//! Isolated D2D overlay review harness, visual fixtures, and unit tests.
use super::*;

#[cfg(test)]
mod skill_tests {
    use super::*;
    #[test]
    fn maestro_popup_keeps_the_last_two_columns_when_the_second_title_is_missing(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let mut overlay = HostOverlay::new(true)?;
        let mut publisher =
            fuze_worker_host::overlay_frame::Publisher::new(Vec::new(), Default::default());
        let mut snapshot = fuze_contract::Snapshot {
            schema_version: 1,
            generation: 1,
            sequence: 1,
            dataset_version: "maestro-fixture".into(),
            selection_confirmed: false,
            actual_stage: fuze_contract::ActualStage::Unknown,
            slots: [
                (1047, "关键暴击"),
                (3116, "将他们放倒倒倒"),
                (3060, "单曲红人"),
                (1996, "升级：耀光"),
            ]
            .map(|(id, name)| Slot::Known {
                id,
                name: name.into(),
                confidence: 1.,
            })
            .into(),
        };
        publisher.publish(snapshot.clone(), true, false, None);
        assert!(overlay.update(publisher.current(), false)?);
        let full = overlay.pixels()?;
        assert_eq!(full.width(), 1010);
        snapshot.sequence += 1;
        snapshot.slots[1] = Slot::Unreadable;
        publisher.publish(snapshot, true, false, None);
        assert!(overlay.update(publisher.current(), false)?);
        assert_eq!(
            overlay.ids(),
            [Some(1047), None, Some(3060), Some(1996)].into()
        );
        assert!(overlay.hidden());
        let partial = overlay.pixels()?;
        assert_eq!(partial.width(), full.width());
        let title = |image: &image::RgbaImage, column: u32| {
            image::imageops::crop_imm(image, 82 + 250 * column, 49, 155, 46).to_image()
        };
        assert_ne!(title(&partial, 1), title(&full, 1));
        for column in [0, 2, 3] {
            assert_eq!(title(&partial, column), title(&full, column));
        }
        Ok(())
    }

    #[test]
    fn reference_fixture_history_and_missing_stage_follow_live_adapter() {
        use fuze_data::contextual_advice::{Choice, StagePattern};
        let mut cards: [Card; 3] = std::array::from_fn(|i| Card {
            id: Some(i as u32 + 1),
            title: format!("合成符文{}", i + 1),
            win: "52.0%".into(),
            score: Some([0.9, 0.8, 0.7][i]),
            ..Default::default()
        });
        let frame = reference_frame_fixture(&cards);
        let history = frame.history.as_ref().unwrap();
        let interval = |id| {
            history.by_augment[&id]
                .comparison
                .as_ref()
                .unwrap()
                .interval
                .unwrap()
        };
        let narrow = interval(1);
        let small = interval(2);
        assert!(small.upper - small.lower > 2. * (narrow.upper - narrow.lower));
        let shown = reference_view_fixture(&cards);
        assert!(shown
            .history
            .iter()
            .all(|h| h.delta == "-8.0 个百分点" && h.relation == "低于英雄均值"));
        assert_eq!(shown.history[0].samples, "1088 场");
        assert_eq!(shown.history[1].samples, "199 场 · 少样本");
        assert_eq!(shown.history[0].rate.unwrap().games, Some(1088));
        assert_eq!(shown.history[0].hero_rate, Some(0.6));
        assert_eq!(shown.history[0].interval, "约95%区间 49.0–55.0%");
        assert_eq!(shown.history[1].interval, "约95%区间 45.1–58.8%");

        let missing = reference_view_fixture_with_source(&cards, None);
        assert_eq!(missing.history, shown.history);
        assert!(missing.preferred(0, Some(1)));
        assert_eq!(missing.decisions[0].choice, Choice::Preferred);
        assert!(missing
            .decisions
            .iter()
            .all(|d| d.stage.pattern == StagePattern::Unavailable));
        assert!(missing.values.iter().flatten().all(|value| value == "—"));
        assert!(missing
            .combos
            .iter()
            .all(|combo| combo.summary == "组合数据尚未就绪"));
        assert!(missing.current_combos.iter().all(|current| !current));
        assert!(missing.routes.iter().all(Vec::is_empty));
        assert!(missing.stage_contrast.iter().all(Option::is_none));
        assert!(missing.stage_rates.iter().flatten().all(Option::is_none));
        assert_eq!(
            cards.each_ref().map(|card| card.score),
            [Some(0.9), Some(0.8), Some(0.7)]
        );

        cards[2].win = "62.0%".into();
        let higher = reference_view_fixture_with_source(&cards, None);
        assert_eq!(higher.history[2].delta, "+2.0 个百分点");
        assert_eq!(higher.history[2].relation, "高于英雄均值");
    }

    #[test]
    fn single_future_route_keeps_partner_name_with_alternatives_without_icons() {
        use fuze_worker_host::stage_reference::Combination;
        let mut snapshot = reference_fixture([Some(1), None, None]);
        snapshot.combinations = Some(
            (0..10)
                .map(|i| Combination {
                    ids: vec![1, if i == 0 { 1004 } else { 2000 + i }],
                    win: 0.62,
                    samples: 1000 - i as u64,
                })
                .collect(),
        );
        let mut cards = [
            Card {
                id: Some(1),
                title: "合成候选".into(),
                win: "52.0%".into(),
                ..Default::default()
            },
            Card {
                id: Some(1004),
                title: "回归基本功".into(),
                ..Default::default()
            },
            Card::default(),
        ];
        // The live display adapter needs no icon catalogue to retain a real
        // partner name. Another offered card is still missing, not owned.
        let reference = reference_view_fixture_with_source(&cards, Some(snapshot.clone()));
        let route = &reference.routes[0][0];
        assert_eq!(route.kind, crate::stage_cards::RouteKind::Future);
        assert_eq!(route.ids, [1004]);
        assert_eq!(route.partners, "回归基本功");
        assert_eq!(route.rate.unwrap().value, 0.62);
        assert_eq!(reference.combo_alternatives[0], 9);

        let long_name = "合成很长很长的待选符文全名";
        cards[1].title = long_name.into();
        let reference = reference_view_fixture_with_source(&cards, Some(snapshot));
        let short = format!("{}…", long_name.chars().take(11).collect::<String>());
        assert_eq!(reference.routes[0][0].partners, short);
        assert!(reference.combos[0].detail.contains(long_name));
    }

    #[test]
    fn evidence_follows_only_the_accepted_frame(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let mut publisher =
            fuze_worker_host::overlay_frame::Publisher::new(vec![], Default::default());
        publisher.publish(
            fuze_contract::Snapshot {
                schema_version: 1,
                generation: 1,
                sequence: 1,
                dataset_version: "16.22".into(),
                selection_confirmed: false,
                actual_stage: fuze_contract::ActualStage::Unknown,
                slots: [
                    Slot::Known {
                        id: 1004,
                        name: "秘术冲拳".into(),
                        confidence: 1.,
                    },
                    Slot::Unreadable,
                    Slot::Unreadable,
                ]
                .into(),
            },
            true,
            false,
            None,
        );
        let accepted = publisher.current().unwrap();
        let mut overlay = HostOverlay::new(true)?;
        assert!(overlay.update(Some(accepted.clone()), false)?);
        let mut stale = (*accepted).clone();
        stale.snapshot.dataset_version = "16.21".into();
        stale.snapshot.sequence += 1;
        assert!(!overlay.update(Some(std::sync::Arc::new(stale)), false)?);
        assert!(std::sync::Arc::ptr_eq(
            &accepted,
            &overlay.accepted_frame().unwrap()
        ));
        assert_eq!(
            overlay.accepted_frame().unwrap().snapshot.dataset_version,
            "16.22"
        );
        overlay.update(None, false)?;
        assert!(overlay.accepted_frame().is_none());
        assert!(overlay.hidden());
        Ok(())
    }
    #[test]
    fn typed_decision_is_the_only_gold_border_source(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        use fuze_data::{
            contextual_advice::{self, Candidate, Choice},
            decision_evidence::Rate,
        };
        let _com = Com::new()?;
        let mut scene = Scene::new()?;
        scene.interactive = false;
        let scores = [0.95, 0.7, 0.8];
        for (i, score) in scores.into_iter().enumerate() {
            scene.cards[i].score = Some(score);
        }
        let candidates: [Candidate; 3] = std::array::from_fn(|i| Candidate {
            id: scene.cards[i].id,
            score: Some(scores[i]),
            stages: [Some(Rate {
                value: [0.6, 0.8, 0.4][i],
                games: Some(10_000),
                wins: None,
            }); 4],
            ..Default::default()
        });
        let mut reference = reference_view_fixture(&scene.cards);
        reference.decisions = contextual_advice::decide(&candidates).into();
        let names = scene
            .cards
            .iter()
            .filter_map(|c| Some((c.id?, c.title.clone())))
            .collect();
        for i in 0..3 {
            reference.reasons[i] = crate::stage_cards::reason_text(&reference.decisions[i], &names);
            reference.stage_summary[i] = crate::stage_cards::stage_text(&reference.decisions[i]);
        }
        reference_candidate_stages(&mut reference, &candidates);
        assert_eq!(reference.decisions[1].choice, Choice::Preferred);
        assert!(!reference.preferred(0, scene.cards[0].id));
        assert!(reference.preferred(1, scene.cards[1].id));
        assert!(!reference.preferred(1, scene.cards[0].id));
        scene.reference = std::sync::Arc::new(reference);
        unsafe {
            let imaging: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let height = scene.base_height();
            let bitmap = imaging.CreateBitmap(
                WIDTH,
                height,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnLoad,
            )?;
            let mut props = properties(D2D1_RENDER_TARGET_TYPE_SOFTWARE, 96.);
            props.pixelFormat.alphaMode = D2D1_ALPHA_MODE_PREMULTIPLIED;
            let target = scene.factory.CreateWicBitmapRenderTarget(&bitmap, &props)?;
            let pixels = |scene: &Scene| -> Result<Vec<u8>> {
                Surface::new(scene, &target)?.draw(scene, &target, false)?;
                let mut pixels = vec![0; (WIDTH * height * 4) as usize];
                bitmap.CopyPixels(std::ptr::null(), WIDTH * 4, &mut pixels)?;
                Ok(pixels)
            };
            let expected = pixels(&scene)?;
            scene.cards[0].score = None;
            scene.cards[2].score = Some(1.);
            assert_eq!(expected, pixels(&scene)?); // A raw score change cannot repaint a different gold frame.
            let mut changed = (*scene.reference).clone();
            changed.decisions[1].candidate_id = Some(99999);
            scene.reference = std::sync::Arc::new(changed);
            let mismatched = pixels(&scene)?;
            assert!((35..scene.card_bottom() as u32).any(|y| {
                let pixel = ((y * WIDTH + 259) * 4) as usize;
                expected[pixel..pixel + 4] != mismatched[pixel..pixel + 4]
            }));
            assert!(scene.selected.is_none());
        }
        Ok(())
    }
    #[test]
    fn cards_ignore_clicks_keep_close_drag_and_repaint(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let _com = Com::new()?;
        let mut window = OwnWindow::new(true)?;
        unsafe {
            window.state.scene.interactive = false;
            let mut bounds = RECT::default();
            GetWindowRect(window.hwnd, &mut bounds)?;
            let point = LPARAM(
                ((bounds.left + 10) as u16 as isize) | (((bounds.top + 10) as u16 as isize) << 16),
            );
            assert_eq!(
                SendMessageW(window.hwnd, WM_NCHITTEST, None, Some(point)).0,
                HTCAPTION as isize
            );

            SendMessageW(
                window.hwnd,
                WM_LBUTTONUP,
                None,
                Some(LPARAM(100 | (100 << 16))),
            );
            assert!(window.state.scene.selected.is_none());
            window.state.draw(window.hwnd)?;
            window.state.surface = None;
            window.state.draw(window.hwnd)?;
            assert!(window.state.surface.is_some());
            SendMessageW(
                window.hwnd,
                WM_SIZE,
                None,
                Some(LPARAM(WIDTH as isize | ((HEIGHT as isize) << 16))),
            );
            window.state.draw(window.hwnd)?;
            SendMessageW(window.hwnd, WM_DISPLAYCHANGE, None, None);
            assert!(window.state.target.is_none());
            window.state.draw(window.hwnd)?;
            assert!(!IsWindowVisible(window.hwnd).as_bool());
            window.state.managed = true;
            SendMessageW(
                window.hwnd,
                WM_LBUTTONUP,
                None,
                Some(LPARAM(735 | (15 << 16))),
            );
            assert!(window.state.dismissed);
        }
        Ok(())
    }

    #[test]
    fn automatic_combination_reference_renders_without_opening_details(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let _com = Com::new()?;
        let mut scene = Scene::new()?;
        scene.interactive = false;
        let scores = scene.cards.each_ref().map(|c| c.score);
        let ids = scene.cards.each_ref().map(|c| c.id);
        let sample = reference_fixture(ids);
        let mut reference = reference_view_fixture_with_source(&scene.cards, Some(sample));
        reference.combos[0] = fuze_worker_host::augment_combos::Reference {
            heading: "当前搭配 · 秘术冲拳".into(),
            summary: "搭配历史胜率 65.0% · 6819 场".into(),
            ids: vec![10],
            partners: "秘术冲拳".into(),
            statistic: "两符文搭配胜率\n65.0% · 6819 场".into(),
            detail: "搭配历史胜率 · ARAMKit 16.22\n与 秘术冲拳：65.0% · 6819 场".into(),
        };
        reference.combos[2] = fuze_worker_host::augment_combos::Reference {
            heading: "当前搭配 · 已选符文甲 + 已选符文乙 + 已选符文丙".into(),
            summary: "搭配历史胜率 42.0% · 120 场 · 少样本".into(),
            ids: vec![10, 11, 12],
            partners: "已选符文甲 + 已选符文乙 + 已选符文丙".into(),
            statistic: "多符文搭配胜率\n42.0% · 120 场 · 少样本".into(),
            detail: "合成少样本组合".into(),
        };
        reference.current_combos = [true, false, true].into();
        reference.routes[0] = vec![reference_route_fixture(
            crate::stage_cards::RouteKind::Current,
            &[10],
            "秘术冲拳",
            Some((0.65, 6819)),
        )];
        reference.routes[2] = vec![reference_route_fixture(
            crate::stage_cards::RouteKind::Current,
            &[10, 11, 12],
            "已选符文甲等3项",
            Some((0.42, 120)),
        )];
        scene.reference = std::sync::Arc::new(reference);
        for (i, id) in [10, 11, 12].into_iter().enumerate() {
            let url = format!("fixture-{id}");
            scene.icon_urls.insert(id, url.clone());
            scene.image_cache.insert(url, scene.icons[i].clone());
        }
        assert!(scene.selected.is_none() && scene.detail.is_none());
        assert_eq!(scene.cards.each_ref().map(|c| c.score), scores);
        review_visible_reference_layout(&scene)?;
        unsafe {
            let imaging: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let height = scene.base_height();
            let bitmap = imaging.CreateBitmap(
                WIDTH,
                height,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnLoad,
            )?;
            let mut props = properties(D2D1_RENDER_TARGET_TYPE_SOFTWARE, 96.);
            props.pixelFormat.alphaMode = D2D1_ALPHA_MODE_PREMULTIPLIED;
            let target = scene.factory.CreateWicBitmapRenderTarget(&bitmap, &props)?;
            let surface = Surface::new(&scene, &target)?;
            surface.draw(&scene, &target, false)?;
            let mut shown = vec![0; (WIDTH * height * 4) as usize];
            bitmap.CopyPixels(std::ptr::null(), WIDTH * 4, &mut shown)?;
            let layouts = [scene.card_layout(0), scene.card_layout(2)];
            let original = scene.reference.clone();
            let mut contrasting = (*original).clone();
            for route in contrasting.routes.iter_mut().flatten() {
                route.partners = "绘制对照伙伴".into();
                if let Some(rate) = &mut route.rate {
                    rate.value = if rate.value == 0. { 1. } else { 0. };
                }
            }
            scene.reference = std::sync::Arc::new(contrasting);
            assert_eq!(scene.base_height(), height);
            Surface::new(&scene, &target)?.draw(&scene, &target, false)?;
            let mut contrasted = vec![0; shown.len()];
            bitmap.CopyPixels(std::ptr::null(), WIDTH * 4, &mut contrasted)?;
            for (i, layout) in [0, 2].into_iter().zip(layouts) {
                assert!(
                    (layout.routes as u32 + 21..layout.routes as u32 + 40).any(|y| {
                        (33 + i * 250..225 + i * 250).any(|x| {
                            let pixel = ((y * WIDTH + x) * 4) as usize;
                            shown[pixel..pixel + 4] != contrasted[pixel..pixel + 4]
                        })
                    })
                );
            }
            scene.reference = original;
            if let Some(path) = std::env::var_os("FUZE_COMBO_REVIEW") {
                let mut pixels = shown.clone();
                for pixel in pixels.chunks_exact_mut(4) {
                    pixel.swap(0, 2);
                }
                image::save_buffer(
                    Path::new(&path),
                    &pixels,
                    WIDTH,
                    height,
                    image::ColorType::Rgba8,
                )?;
            }
            scene.image_cache.remove("fixture-12");
            let missing = Surface::new(&scene, &target)?;
            missing.draw(&scene, &target, false)?;
            let mut without_icons = vec![0; shown.len()];
            bitmap.CopyPixels(std::ptr::null(), WIDTH * 4, &mut without_icons)?;
            assert_eq!(shown, without_icons);
        }
        Ok(())
    }
    #[test]
    fn recommendation_evidence_offscreen() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let _com = Com::new()?;
        let mut cards = fuze_worker_host::overlay_frame::skill_cards();
        for (i, a) in cards.iter_mut().take(3).enumerate() {
            a.id = i as u32 + 1;
            a.name = ["海洋龙魂", "家园卫士", "蓝色屏障"][i].into();
            a.win = [Some(0.5508), Some(0.5506), None][i];
            a.pick = Some(0.12);
            a.description = "离线合成展示，不读取游戏或个人数据。".into();
            a.provenance = "胜率来源：对局统计 / WORLD · 补丁 16.21".into();
            a.evidence = fuze_data::recommendations::Evidence::from_stats(&serde_json::json!({
                "games": ([Some(423u64), None, None][i]), "rank":i+1,
                "rankSource":fuze_data::tencent::SOURCE,"winRateSource":"fixture",
                "winRateDate":"2026-10-24"}));
        }
        let mut publisher = fuze_worker_host::overlay_frame::Publisher::new(
            cards[..3].to_vec(),
            [(1, 0.9), (2, 0.8), (3, 0.7)].into_iter().collect(),
        );
        publisher.publish(
            fuze_contract::Snapshot {
                schema_version: 1,
                generation: 1,
                sequence: 1,
                dataset_version: "fixture".into(),
                selection_confirmed: false,
                actual_stage: fuze_contract::ActualStage::Unknown,
                slots: CardSlots::from_fn(Layout::Three, |i| Slot::Known {
                    id: i as u32 + 1,
                    name: cards[i].name.clone(),
                    confidence: 1.,
                }),
            },
            true,
            false,
            None,
        );
        let mut scene = Scene::new()?;
        scene.cards = frame_cards(&publisher.current().unwrap());
        scene.reference = crate::stage_cards::Reference::preview(&publisher.current().unwrap(), 4);
        assert_eq!(scene.cards[0].samples, "胜率样本 · 423 场");
        assert_eq!(scene.cards[1].samples, "胜率样本数未提供");
        assert_eq!(scene.cards[2].samples, "暂无胜率统计");
        assert!(scene.cards[2].ranking.contains("第 3"));
        assert!(scene.cards[0].description.contains("2026-10-24"));
        assert_eq!(
            scene.cards.map(|c| c.score),
            [Some(0.9), Some(0.8), Some(0.7)].into()
        );
        scene.cards = frame_cards(&publisher.current().unwrap());
        scene.select(Some(0))?;
        unsafe {
            let imaging: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let height = scene.base_height() + DETAIL_HEIGHT;
            let bitmap = imaging.CreateBitmap(
                WIDTH,
                height,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnLoad,
            )?;
            let mut props = properties(D2D1_RENDER_TARGET_TYPE_SOFTWARE, 96.);
            props.pixelFormat.alphaMode = D2D1_ALPHA_MODE_PREMULTIPLIED;
            let target = scene.factory.CreateWicBitmapRenderTarget(&bitmap, &props)?;
            Surface::new(&scene, &target)?.draw(&scene, &target, false)?;
            if let Some(path) = std::env::var_os("FUZE_EVIDENCE_REVIEW") {
                let mut pixels = vec![0; (WIDTH * height * 4) as usize];
                bitmap.CopyPixels(std::ptr::null(), WIDTH * 4, &mut pixels)?;
                for pixel in pixels.chunks_exact_mut(4) {
                    pixel.swap(0, 2);
                }
                image::save_buffer(
                    Path::new(&path),
                    &pixels,
                    WIDTH,
                    height,
                    image::ColorType::Rgba8,
                )?;
            }
        }
        Ok(())
    }
    #[test]
    fn crown_overlay_renders_transparent_per_card_crowns_and_ignores_card_clicks(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        use fuze_data::contextual_advice::{Choice, Tier};
        let mut overlay = HostOverlay::new_crown(true)?;
        assert!(overlay.window.state.scene.crown_mode);
        let cards = [
            Card {
                id: Some(1001),
                title: "残暴".into(),
                win: "47.7%".into(),
                pick: "8.2%".into(),
                score: Some(0.42),
                samples: "胜率样本 · 8200 场".into(),
                ..Default::default()
            },
            Card {
                id: Some(1002),
                title: "闪现向前".into(),
                win: "57.6%".into(),
                pick: "16.4%".into(),
                score: Some(0.91),
                samples: "胜率样本 · 11200 场".into(),
                ..Default::default()
            },
            Card {
                id: Some(1003),
                title: "小丑学院".into(),
                win: "54.8%".into(),
                pick: "12.5%".into(),
                score: Some(0.79),
                samples: "胜率样本 · 9400 场".into(),
                ..Default::default()
            },
        ];
        let mut reference = reference_view_fixture(&cards);
        reference.tiers = [Some(Tier::C), Some(Tier::S), Some(Tier::A)].into();
        reference.decisions[0].choice = Choice::NotAdvised;
        reference.decisions[0].candidate_id = Some(1001);
        reference.decisions[1].choice = Choice::Preferred;
        reference.decisions[1].candidate_id = Some(1002);
        reference.decisions[2].choice = Choice::Optional;
        reference.decisions[2].candidate_id = Some(1003);
        reference.history[0].delta_points = Some(-4.4);
        reference.history[1].delta_points = Some(5.5);
        reference.history[2].delta_points = Some(2.7);
        reference.history[0].hero_rate = Some(0.521);
        reference.history[1].hero_rate = Some(0.521);
        reference.history[2].hero_rate = Some(0.521);
        reference.current_combos = [false, true, false].into();
        reference.routes[1] = vec![reference_route_fixture(
            crate::stage_cards::RouteKind::Current,
            &[10],
            "秘术冲拳",
            Some((0.648, 4210)),
        )];
        reference.signatures[1] = Some(fuze_data::signature_augments::SignatureTag {
            augment_id: 1002,
            rarity: 2,
            hidden_gem: false,
            score: 26.4,
            delta_points: 7.8,
            specificity_points: 6.4,
            pick_affinity: 21.9,
            combo_peak: Some(0.695),
            combo_count: 3,
            badge: "本命爽局".into(),
            callout: "本英雄专属强卡 · 搭组合69.5%".into(),
        });
        reference.signatures[2] = Some(fuze_data::signature_augments::SignatureTag {
            augment_id: 1003,
            rarity: 1,
            hidden_gem: true,
            score: 21.1,
            delta_points: 5.2,
            specificity_points: 4.1,
            pick_affinity: 18.4,
            combo_peak: None,
            combo_count: 0,
            badge: "隐藏神卡".into(),
            callout: "金阶隐藏神卡 · 本英雄热门核心".into(),
        });
        reference.enemy_summary = "对面多坦 · 多回血(出重伤)".into();
        reference.matchup_cues[0] = Some("针对多坦 · 打肉收益高".into());
        overlay.window.state.scene.cards = cards.into();
        overlay.window.state.scene.reference = std::sync::Arc::new(reference);
        overlay.window.state.scene.caption = "16.23".into();
        let img = overlay.pixels()?;
        assert_eq!(img.width(), CROWN_W_3);
        assert_eq!(img.height(), CROWN_H);
        // Gaps between crowns (e.g. x=350, y=90) must remain 100% transparent!
        assert_eq!(img.get_pixel(350, 90)[3], 0);
        // Inside the center preferred crown (x=520, y=90) must be opaque!
        assert!(img.get_pixel(520, 90)[3] > 200);
        if let Some(path) = std::env::var_os("FUZE_CROWN_REVIEW") {
            img.save(Path::new(&path))?;
        }
        // Also verify mid-reroll transition frame (slot 1 swapped from 47.7% -> 57.6% at t=0.45)
        overlay.window.state.scene.slot_anims[1] = Some(SlotAnim {
            started: Instant::now(),
            prev_win: Some(0.477),
            is_reroll_swap: true,
        });
        overlay.window.state.scene.anim_override = Some(0.45);
        assert!(overlay.window.state.scene.has_active_anim());
        let anim_img = overlay.pixels()?;
        assert_eq!(anim_img.width(), CROWN_W_3);
        assert_eq!(anim_img.height(), CROWN_H);
        assert_ne!(anim_img.as_raw(), img.as_raw());
        if let Some(path) = std::env::var_os("FUZE_CROWN_ANIM_REVIEW") {
            anim_img.save(Path::new(&path))?;
        }
        overlay.window.state.scene.anim_override = None;
        overlay.window.state.scene.slot_anims = [None; 4];
        unsafe {
            // Verify Crown Canvas uses WS_EX_LAYERED | WS_EX_TRANSPARENT for true cross-process click-through!
            let canvas_ex = GetWindowLongPtrW(overlay.window.hwnd, GWL_EXSTYLE) as u32;
            assert_ne!(canvas_ex & WS_EX_LAYERED.0, 0);
            assert_ne!(canvas_ex & WS_EX_TRANSPARENT.0, 0);
            let mut bounds = RECT::default();
            GetWindowRect(overlay.window.hwnd, &mut bounds)?;
            let scale = (bounds.right - bounds.left).max(1) as f32 / CROWN_W_3 as f32;
            let card_pt = LPARAM(
                ((bounds.left + (520. * scale) as i32) as u16 as isize)
                    | (((bounds.top + (90. * scale) as i32) as u16 as isize) << 16),
            );
            assert_eq!(
                SendMessageW(overlay.window.hwnd, WM_NCHITTEST, None, Some(card_pt)).0,
                HTTRANSPARENT as isize
            );
            // Verify sibling micro-handle HWND is interactive (drag on body, click on close X)
            let handle_hwnd = overlay.window.handle_hwnd.expect("separate handle HWND");
            let handle_ex = GetWindowLongPtrW(handle_hwnd, GWL_EXSTYLE) as u32;
            assert_ne!(handle_ex & WS_EX_LAYERED.0, 0);
            assert_eq!(handle_ex & WS_EX_TRANSPARENT.0, 0);
            let mut hb = RECT::default();
            GetWindowRect(handle_hwnd, &mut hb)?;
            let drag_pt =
                LPARAM(((hb.left + 20) as u16 as isize) | (((hb.top + 10) as u16 as isize) << 16));
            assert_eq!(
                SendMessageW(handle_hwnd, WM_NCHITTEST, None, Some(drag_pt)).0,
                HTCAPTION as isize
            );
            let close_pt =
                LPARAM(((hb.right - 8) as u16 as isize) | (((hb.top + 10) as u16 as isize) << 16));
            assert_eq!(
                SendMessageW(handle_hwnd, WM_NCHITTEST, None, Some(close_pt)).0,
                HTCLIENT as isize
            );
        }
        Ok(())
    }

    #[test]
    fn skill_cards_render_offscreen_without_statistics_or_stage_reference(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let _com = Com::new()?;
        let mut publisher =
            fuze_worker_host::overlay_frame::Publisher::new(vec![], Default::default());
        publisher.publish(
            fuze_contract::Snapshot {
                schema_version: 1,
                generation: 1,
                sequence: 1,
                dataset_version: "zh-CN@16.20.4-augments16.21".into(),
                selection_confirmed: false,
                actual_stage: fuze_contract::ActualStage::Unknown,
                slots: ["重型", "力量", "厄运"]
                    .map(|n| fuze_contract::skill_choice::read(n, 1.).unwrap())
                    .into(),
            },
            true,
            false,
            None,
        );
        let mut scene = Scene::new()?;
        scene.cards = frame_cards(&publisher.current().unwrap());
        scene.caption = "五杀摇滚 · 技能强化".into();
        scene.icons = scene
            .cards
            .iter()
            .map(|card| {
                image::load_from_memory(crate::public_art::bytes(&card.icon).unwrap())
                    .unwrap()
                    .into_rgba8()
            })
            .collect();
        assert!(scene
            .cards
            .iter()
            .all(|c| c.score.is_none() && c.win == "—" && c.pick == "—"));
        scene.select(Some(2))?;
        assert!(scene.detail.is_some());
        // WIC render target only: no HWND, application startup, input or game access.
        unsafe {
            let imaging: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let height = scene.base_height() + DETAIL_HEIGHT;
            let bitmap = imaging.CreateBitmap(
                WIDTH,
                height,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnLoad,
            )?;
            let mut props = properties(D2D1_RENDER_TARGET_TYPE_SOFTWARE, 96.);
            props.pixelFormat.alphaMode = D2D1_ALPHA_MODE_PREMULTIPLIED;
            let target = scene.factory.CreateWicBitmapRenderTarget(&bitmap, &props)?;
            Surface::new(&scene, &target)?.draw(&scene, &target, false)?;
            if let Some(path) = std::env::var_os("FUZE_SKILL_REVIEW") {
                let mut pixels = vec![0u8; (WIDTH * height * 4) as usize];
                bitmap.CopyPixels(std::ptr::null(), WIDTH * 4, &mut pixels)?;
                for pixel in pixels.chunks_exact_mut(4) {
                    pixel.swap(0, 2);
                }
                image::save_buffer(
                    Path::new(&path),
                    &pixels,
                    WIDTH,
                    height,
                    image::ColorType::Rgba8,
                )?;
            }
        }
        Ok(())
    }
}

/// Review only the text and typed modules actually painted on passive cards.
/// Partner names intentionally use one-line ellipsis; numerical labels do not.
pub(super) fn review_visible_reference_layout(
    scene: &Scene,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let fits = |text: &str, format: usize, width: f32, height: f32, ellipsis: bool| {
        let text: Vec<_> = text.encode_utf16().collect();
        unsafe {
            let layout = scene
                .dw
                .CreateTextLayout(&text, &scene.formats[format], width, 32768.)?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            Ok::<_, windows::core::Error>(
                metrics.height <= height
                    && (ellipsis || metrics.width <= width)
                    && (!ellipsis || metrics.lineCount <= 1),
            )
        }
    };
    for (i, card) in scene.cards.iter().enumerate() {
        if card
            .id
            .is_none_or(|id| fuze_contract::skill_choice::get(id).is_some())
        {
            continue;
        }
        let layout = scene.card_layout(i);
        let history = &scene.reference.history[i];
        if let Some((label, _, _)) = scene
            .reference
            .decision(i, card.id)
            .and_then(|decision| choice_badge(decision.choice))
        {
            let width = label.chars().count() as f32 * 12. + 18.;
            if !fits(label, 8, width - 16., 20., false)?
                || !fits(
                    concise_reason(&scene.reference, i, card.id),
                    6,
                    TITLE_WIDTH - width - 6.,
                    18.,
                    false,
                )?
            {
                return Err(format!("choice-label-clipped:{i}").into());
            }
        }
        if let Some(y) = layout.history {
            let rate = history.rate.ok_or("history-layout-without-typed-rate")?;
            let win = format!("{:.1}%", rate.value * 100.);
            if !fits(&win, 3, 112., 40., false)? || y + 72. > layout.bottom {
                return Err(format!("history-value-clipped:{i}").into());
            }
            if let Some(n) = history.rate.and_then(|rate| rate.games) {
                let samples = if n < 200 {
                    format!("{} · 少样本", sample_count(n))
                } else {
                    sample_count(n)
                };
                if !fits(&samples, 11, 132., 17., false)? {
                    return Err(format!("history-samples-clipped:{i}").into());
                }
            }
            if let (Some(hero), Some(delta)) = (history.hero_rate, history.delta_points) {
                if !fits(
                    &format!("英雄均值 {:.1}%", hero * 100.),
                    7,
                    100.,
                    16.,
                    false,
                )? || !fits(&format!("{delta:+.1} 个百分点"), 6, 100., 18., false)?
                {
                    return Err(format!("history-baseline-clipped:{i}").into());
                }
            }
        }
        if let Some(stage) = &scene.reference.stage_contrast[i] {
            let y = layout.stage.ok_or("stage-layout-missing")?;
            if stage.other_slot >= scene.cards.len()
                || stage.other_slot == i
                || y + 34. > layout.bottom
            {
                return Err(format!("stage-layout-invalid:{i}").into());
            }
            if !fits("分次对比", 7, 62., 15., false)?
                || !fits(
                    &format!(
                        "对{}卡",
                        crate::stage_cards::slot_label(scene.cards.len(), stage.other_slot)
                    ),
                    6,
                    62.,
                    16.,
                    false,
                )?
            {
                return Err(format!("stage-label-clipped:{i}").into());
            }
        } else if layout.stage.is_some() {
            return Err("empty-stage-reserved-space".into());
        }
        for (row, route) in scene.reference.routes[i]
            .iter()
            .filter(|r| r.kind != crate::stage_cards::RouteKind::Future)
            .take(2)
            .enumerate()
        {
            use crate::stage_cards::RouteKind;
            let label = match route.kind {
                RouteKind::Current => "当前搭配",
                RouteKind::Future => "后续留意",
                RouteKind::CrossHero => "跨英雄参考",
            };
            let rate = route.rate.filter(|_| route.kind != RouteKind::CrossHero);
            let label = if rate.and_then(|rate| rate.games).is_some_and(|n| n < 200) {
                format!("{label} · 少样本")
            } else {
                label.into()
            };
            if route.ids.is_empty()
                || route.partners.trim().is_empty()
                || !fits(&label, 7, 124., 16., false)?
                || !fits(
                    &route.partners,
                    9,
                    if rate.is_some() { 136. } else { 192. },
                    19.,
                    true,
                )?
                || layout.routes + row as f32 * 52. + 44. > layout.bottom
            {
                return Err(format!("route-label-clipped:{i}:{row}").into());
            }
            if let Some(rate) = rate {
                if !fits(&format!("{:.1}%", rate.value * 100.), 12, 54., 20., false)? {
                    return Err(format!("route-value-clipped:{i}:{row}").into());
                }
                if let Some(n) = rate.games {
                    let samples = sample_count(n);
                    if !fits(&samples, 11, 60., 17., false)? {
                        return Err(format!("route-samples-clipped:{i}:{row}").into());
                    }
                }
            }
        }
        if let Some(primary) = scene.reference.future_targets[i].first() {
            if !fits(&primary.name, 9, 170., 19., true)? || layout.future + 44. > layout.bottom {
                return Err(format!("future-primary-clipped:{i}").into());
            }
            let (items, height) = scene.future_secondary_layout(i);
            for item in items {
                if !fits(
                    &scene.reference.future_targets[i][item.index].name,
                    13,
                    item.width - 18.,
                    18.,
                    true,
                )? {
                    return Err(format!("future-target-clipped:{i}").into());
                }
            }
            if height > 0. && layout.future + 52. + height > layout.bottom {
                return Err(format!("future-secondary-clipped:{i}").into());
            }
        }
        if let Some(notice) = &scene.reference.mechanisms[i] {
            if !fits(&notice.summary, 6, 196., 31., false)?
                || layout.notice.is_none_or(|y| y + 36. > layout.bottom)
            {
                return Err(format!("mechanism-notice-clipped:{i}").into());
            }
        }
        if layout.bottom > scene.card_bottom() {
            return Err("card-module-outside-panel".into());
        }
    }
    if !scene.reference.footer.is_empty()
        && (!fits(&scene.reference.footer, 7, 732., 17., false)?
            || scene.card_bottom() + 25. > scene.base_height() as f32)
    {
        return Err("reference-footer-clipped".into());
    }
    Ok(())
}

fn reference_route_fixture(
    kind: crate::stage_cards::RouteKind,
    ids: &[u32],
    partners: &str,
    statistic: Option<(f64, u64)>,
) -> crate::stage_cards::RouteDisplay {
    crate::stage_cards::RouteDisplay {
        kind,
        ids: ids.to_vec(),
        partners: partners.into(),
        rate: statistic.map(|(value, games)| fuze_data::decision_evidence::Rate {
            value,
            games: Some(games),
            wins: None,
        }),
    }
}

/// Populate offline stage graphics from the same typed candidate evidence used
/// by the existing decision, never by parsing a formatted percentage or reason.
fn reference_candidate_stages(
    reference: &mut crate::stage_cards::Comparison,
    candidates: &[fuze_data::contextual_advice::Candidate; 3],
) {
    use fuze_data::contextual_advice::{self, Reason};
    for i in 0..3 {
        reference.stage_rates[i] = candidates[i].stages;
        let requested = match reference.decisions[i].reason {
            Reason::StageAdvantage { other } | Reason::StageAlternative { other } => Some(other),
            _ => None,
        };
        reference.stage_contrast[i] = candidates
            .iter()
            .enumerate()
            .filter(|(other, _)| *other != i)
            .filter_map(|(other_slot, candidate)| {
                contextual_advice::stage_contrast(&candidates[i], candidate).map(|contrast| {
                    (
                        requested == Some(contrast.other),
                        other_slot,
                        contrast.orders,
                    )
                })
            })
            .max_by_key(|(requested, _, _)| *requested)
            .map(|(_, other_slot, orders)| crate::stage_cards::StageDisplay { other_slot, orders });
    }
}

pub(super) fn reference_fixture(
    ids: impl Into<CardSlots<Option<u32>>>,
) -> fuze_worker_host::stage_reference::Snapshot {
    use fuze_worker_host::stage_reference::{Row, Snapshot};
    let ids = ids.into();
    let mut rows: [Vec<Row>; 5] = Default::default();
    for stage in 1..=4 {
        for (index, id) in ids.iter().copied().enumerate() {
            let Some(id) = id else { continue };
            if index == 2 && stage == 4 {
                continue;
            }
            rows[stage].push(Row {
                id,
                win: 0.49 + (stage + index) as f64 * 0.025,
                pick: 0.12,
                samples: if index == 1 && stage == 2 {
                    199
                } else {
                    531 + stage as u64
                },
            });
        }
    }
    Snapshot {
        combinations: Some(Vec::new()),
        schema: 1,
        champion: 4,
        patch: "16.20".into(),
        date: "2026-10-16".into(),
        data_path: String::new(),
        fetched: fuze_worker_host::stage_reference::now(),
        rows,
    }
}

pub(super) fn reference_contrast_fixture(
    ids: CardSlots<Option<u32>>,
) -> fuze_worker_host::stage_reference::Snapshot {
    let mut source = reference_fixture(ids);
    for stage in 1..=4 {
        for (i, row) in source.rows[stage].iter_mut().enumerate() {
            row.win = if i == 0 {
                if stage <= 2 {
                    0.8
                } else {
                    0.4
                }
            } else {
                0.6
            };
            row.samples = 10_000;
        }
    }
    source
}

/// Synthetic data for isolated WIC/hidden-window review, never a live data fallback.
/// Parsing display percentages is confined to this offline fixture so the mock
/// history describes the exact rates already drawn on the cards.
fn reference_frame_fixture(cards: &[Card]) -> Frame {
    use fuze_data::{
        decision_evidence::{HeroReference, HistoryContext, Rate, Scope},
        recommendations::{Evidence, Recommendation},
    };
    let scope = Scope {
        source: fuze_data::aramkit::SOURCE.into(),
        patch: "16.20".into(),
        date: "2026-10-16".into(),
        region: "地区未标明".into(),
    };
    let recommendations = cards
        .iter()
        .enumerate()
        .filter_map(|(i, card)| {
            let value = card.win.strip_suffix('%')?.parse::<f64>().ok()? / 100.;
            if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                return None;
            }
            Some((
                card.id?,
                Recommendation {
                    evidence: Evidence {
                        games: Some(if i == 1 { 199 } else { 1088 }),
                        win_date: scope.date.clone(),
                        ..Default::default()
                    },
                    win_rate: Some(value),
                    pick_rate: None,
                    score: card.score,
                    origin: scope.source.clone(),
                    region: scope.region.clone(),
                    patch: scope.patch.clone(),
                },
            ))
        })
        .collect();
    let history = HistoryContext::new(
        "16.20".into(),
        4,
        Some(HeroReference {
            champion: 4,
            rate: Rate {
                value: 0.6,
                games: Some(10_000),
                wins: None,
            },
            scope,
        }),
        &recommendations,
    );
    let layout = if cards.len() == 4 {
        Layout::Four
    } else {
        Layout::Three
    };
    Frame {
        context: 1,
        selection_cycle: 1,
        snapshot: fuze_contract::Snapshot {
            schema_version: 1,
            generation: 1,
            sequence: 1,
            dataset_version: "16.20".into(),
            selection_confirmed: false,
            actual_stage: fuze_contract::ActualStage::Unknown,
            slots: CardSlots::from_fn(layout, |i| {
                let card = &cards[i];
                card.id.map_or(Slot::Unreadable, |id| Slot::Known {
                    id,
                    name: card.title.clone(),
                    confidence: 1.,
                })
            }),
        },
        retained: false,
        deadline: None,
        cards: layout.empty_slots(),
        scores: CardSlots::from_fn(layout, |i| cards[i].score),
        history: Some(std::sync::Arc::new(history)),
    }
}

pub(super) fn reference_view_fixture_with_source(
    cards: &[Card],
    source: Option<fuze_worker_host::stage_reference::Snapshot>,
) -> crate::stage_cards::Comparison {
    let frame = reference_frame_fixture(cards);
    let mut view = (*crate::stage_cards::Reference::review(&frame, 4, source)).clone();
    view.source.push_str(" · 离线合成比较样例");
    view
}

fn reference_view_fixture(cards: &[Card]) -> crate::stage_cards::Comparison {
    let ids = [cards[0].id, cards[1].id, cards[2].id];
    reference_view_fixture_with_source(cards, Some(reference_fixture(ids)))
}
/// Narrow artwork review: public bundle, synthetic missing URL and an isolated disk cache.
/// Real worker completion updates the same frame. No download, discovery or system input.
pub fn review_icons(
    data: &Path,
    output: &Path,
) -> std::result::Result<serde_json::Value, Box<dyn std::error::Error>> {
    use fuze_contract::{ActualStage, Snapshot};
    use fuze_worker_host::{overlay_frame::Publisher, update_io};
    std::fs::create_dir_all(output)?;
    let roots = [fuze_data::Root {
        path: data.into(),
        source: fuze_data::Source::Bundled,
    }];
    let prepared = fuze_data::prepare(&roots, fuze_data::Locale::ZhCn, fuze_data::Scope::Ocr)?;
    let catalog = prepared.recognition_cards();
    let mut unique = std::collections::HashSet::new();
    for card in &catalog {
        if card.icon.is_empty() || !unique.insert(card.icon.clone()) {
            continue;
        }
        image::load_from_memory(
            crate::public_art::bytes(&card.icon).ok_or("bundled-icon-missing")?,
        )?;
    }
    let cards: Vec<_> = catalog
        .into_iter()
        .filter(|c| crate::public_augment_art::bytes(&c.icon).is_some())
        .take(3)
        .collect();
    if cards.len() != 3 {
        return Err("icon-review-data".into());
    }
    let mut snapshot = Snapshot {
        schema_version: 1,
        generation: 1,
        sequence: 1,
        dataset_version: prepared.identity(),
        selection_confirmed: false,
        actual_stage: ActualStage::Unknown,
        slots: CardSlots::from_fn(Layout::Three, |i| Slot::Known {
            id: cards[i].id,
            name: cards[i].name.clone(),
            confidence: 1.,
        }),
    };
    let mut publisher = Publisher::with_catalog(vec![], cards.clone(), Default::default());
    publisher.publish(snapshot.clone(), true, false, None);
    let frame = publisher.current().unwrap();
    if frame.cards.iter().any(|c| {
        c.as_ref()
            .is_none_or(|c| c.icon.is_empty() || c.win.is_some() || c.pick.is_some())
    }) {
        return Err("icon-metadata-fallback".into());
    }
    let before = unsafe { GetForegroundWindow() };
    let mut overlay = HostOverlay::new(true)?;
    overlay.update(Some(frame), false)?;
    if overlay
        .window
        .state
        .scene
        .icons
        .iter()
        .any(|i| i.width() <= 1)
    {
        return Err("bundled-icon-not-rendered".into());
    }
    overlay.render(&output.join("bundled-three-icons.png"))?;
    let mut late = cards.clone();
    late[0].icon = "https://cdn.dtodo.cn/hextech/augment-icons/fuze_icon_review.png".into();
    let url = late[0].icon.clone();
    late[1].icon = url.clone();
    let mut publisher = Publisher::with_catalog(vec![], late, Default::default());
    snapshot.sequence += 1;
    publisher.publish(snapshot, true, false, None);
    overlay.update(publisher.current(), false)?;
    overlay.render(&output.join("missing-icon-placeholder.png"))?;
    let ids = overlay.ids();
    let revision = overlay.revisions();
    overlay.window.state.scene.select(Some(1))?;
    overlay.dismiss();
    // The cache root is private to this explicit child review, never the installed app's data.
    let previous = std::env::var_os("LOCALAPPDATA");
    struct Restore(Option<std::ffi::OsString>);
    impl Drop for Restore {
        fn drop(&mut self) {
            if let Some(v) = &self.0 {
                std::env::set_var("LOCALAPPDATA", v);
            } else {
                std::env::remove_var("LOCALAPPDATA");
            }
        }
    }
    let _restore = Restore(previous);
    let profile = output.join("isolated-profile");
    let cache = profile.join("FuzeRustPreview/icon-cache");
    std::fs::create_dir_all(&cache)?;
    let key = format!("{}|{url}", prepared.identity());
    let hash = update_io::hex(&update_io::digest(key.as_bytes(), false)?);
    std::fs::write(
        cache.join(format!("{hash}.png")),
        crate::public_art::bytes(&cards[0].icon).unwrap(),
    )?;
    std::env::set_var("LOCALAPPDATA", profile);
    let service = ArtService::new(vec![], false)?;
    let request = overlay.art_request.clone().ok_or("icon-request-missing")?;
    if request.download {
        return Err("icon-review-download-enabled".into());
    }
    service.request(Some(request));
    overlay.art = Some(service);
    let until = Instant::now() + std::time::Duration::from_secs(3);
    while !overlay.window.state.scene.image_cache.contains_key(&url) {
        if Instant::now() >= until || !overlay.placement() {
            return Err("icon-worker-not-published".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    if overlay.ids() != ids
        || overlay.revisions() != revision + 1
        || overlay
            .window
            .state
            .scene
            .icons
            .iter()
            .any(|i| i.width() <= 1)
        || !overlay.dismissed()
        || !overlay.hidden()
        || overlay.window.state.scene.selected != Some(1)
    {
        return Err("icon-refresh-state-changed".into());
    }
    overlay.window.state.scene.select(None)?;
    overlay.render(&output.join("late-cache-icon.png"))?;
    // A partial OCR, refresh, and temporary empty publication must respect X.
    let mut changed = publisher.current().unwrap().snapshot.clone();
    changed.sequence += 1;
    changed.slots[1] = Slot::Unreadable;
    publisher.publish(changed.clone(), true, false, None);
    overlay.update(publisher.current(), false)?;
    if !overlay.dismissed() {
        return Err("partial-reopened-dismissed-window".into());
    }
    overlay.update(None, false)?;
    changed.sequence += 1;
    publisher.publish(changed.clone(), true, false, None);
    overlay.update(publisher.current(), false)?;
    if !overlay.dismissed() {
        return Err("temporary-empty-reopened-dismissed-window".into());
    }
    publisher.end_selection();
    changed.sequence += 1;
    publisher.publish(changed, true, false, None);
    overlay.update(publisher.current(), false)?;
    if overlay.dismissed() {
        return Err("new-selection-stayed-dismissed".into());
    }
    if before != unsafe { GetForegroundWindow() } {
        return Err("icon-review-foreground-changed".into());
    }
    let report = serde_json::json!({"passed":true,"bundled_unique_icons":unique.len(),"missing_statistics_keep_icons":true,"late_cache_without_new_ocr":true,"shared_icon_fills_all_positions":true,"single_icon_repaint":true,"description_and_dismissal_preserved":true,"placeholder_rendered":true,"foreground_unchanged":true,"game_access":false,"network":false,"system_input":false});
    std::fs::write(
        output.join("icon-review.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    Ok(report)
}
pub fn review(output: &Path) -> std::result::Result<serde_json::Value, Box<dyn std::error::Error>> {
    let _com = Com::new()?;
    let mut scene = Scene::new()?;
    scene.interactive = false;
    scene.reference = std::sync::Arc::new(reference_view_fixture(&scene.cards));
    let mut cases = Vec::new();
    let corpus: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/augment-title-corpus.json"))?;
    let names = corpus["names"].as_array().ok_or("title-corpus-invalid")?;
    let mut max_title_height = 0f32;
    for value in names {
        let name = value.as_str().ok_or("title-corpus-invalid")?;
        let utf16 = name.encode_utf16().collect::<Vec<_>>();
        unsafe {
            // Measure without a height limit so clipping cannot make the test pass.
            let layout =
                scene
                    .dw
                    .CreateTextLayout(&utf16, &scene.formats[5], TITLE_WIDTH, 32768.)?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            max_title_height = max_title_height.max(metrics.height);
            if metrics.height > TITLE_HEIGHT || metrics.width > TITLE_WIDTH || metrics.lineCount > 2
            {
                return Err(format!(
                    "real-title-does-not-fit:{name}:{:?}",
                    (metrics.width, metrics.height, metrics.lineCount)
                )
                .into());
            }
        }
    }
    unsafe {
        let imaging: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        for dpi in [96u32, 120, 144, 168, 192] {
            let width = WIDTH * dpi / 96;
            let height = HEIGHT * dpi / 96;
            let bitmap = imaging.CreateBitmap(
                width,
                height,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnLoad,
            )?;
            let mut props = properties(D2D1_RENDER_TARGET_TYPE_SOFTWARE, dpi as f32);
            props.pixelFormat.alphaMode = D2D1_ALPHA_MODE_PREMULTIPLIED;
            let target = scene.factory.CreateWicBitmapRenderTarget(&bitmap, &props)?;
            let surface = Surface::new(&scene, &target)?;
            surface.draw(&scene, &target, false)?;
            let mut timings = Vec::new();
            for _ in 0..24 {
                let at = Instant::now();
                surface.draw(&scene, &target, false)?;
                timings.push(at.elapsed().as_secs_f64() * 1000.);
            }
            let original = scene.cards.clone();
            let original_icons = scene.icons.clone();
            let original_reference = scene.reference.clone();
            for variant in [
                "complete",
                "partial",
                "long-title",
                "overflow-title",
                "missing-data",
                "missing-stage-data",
                "stage-and-combo",
                "context-override",
                "future-route",
                "stage-contrast",
                "cross-hero-route",
                "cross-hero-long-route",
                "mechanism-notice",
            ] {
                scene.cards = original.clone();
                scene.icons = original_icons.clone();
                scene.reference = original_reference.clone();
                if variant == "partial" {
                    scene.cards[1] = Card::default();
                    scene.reference = std::sync::Arc::new(reference_view_fixture(&scene.cards));
                } else if variant == "long-title" {
                    scene.cards[0].title = "踢踏舞".into();
                    scene.cards[1].title = "你摸不到".into();
                    scene.cards[2].title = "任务：沃格勒特的巫师帽".into();
                    for (i, icon) in [
                        "tapdancer_large.png",
                        "canttouchthis_large.png",
                        "quest_woogletswitchcap_large.png",
                    ]
                    .iter()
                    .enumerate()
                    {
                        let bytes = crate::public_art::bytes(&format!(
                            "https://cdn.dtodo.cn/hextech/augment-icons/{icon}"
                        ))
                        .ok_or("title-fixture-icon-missing")?;
                        scene.icons[i] = image::load_from_memory(bytes)?.into_rgba8();
                    }
                } else if variant == "overflow-title" {
                    scene.cards[2].title = "超长强化符文名称".repeat(10);
                } else if variant == "missing-data" {
                    scene.cards[0].score = None;
                    scene.cards[0].win = "—".into();
                    scene.cards[0].pick = "—".into();
                    let mut reference = reference_view_fixture(&scene.cards);
                    reference.history[0] =
                        crate::stage_cards::Comparison::default().history[0].clone();
                    scene.reference = std::sync::Arc::new(reference);
                    if scene.card_layout(0).history.is_some() {
                        return Err("missing-history-fixture-reserved-module".into());
                    }
                } else if variant == "missing-stage-data" {
                    scene.reference =
                        std::sync::Arc::new(reference_view_fixture_with_source(&scene.cards, None));
                    if scene.reference.stage_contrast.iter().any(Option::is_some)
                        || scene
                            .reference
                            .routes
                            .iter()
                            .any(|routes| !routes.is_empty())
                        || (0..3).any(|i| scene.card_layout(i).stage.is_some())
                    {
                        return Err("missing-stage-fixture-has-empty-module".into());
                    }
                } else if variant == "stage-and-combo" {
                    let mut reference = (*original_reference).clone();
                    reference.combos[0] = fuze_worker_host::augment_combos::Reference {
                        heading: "当前搭配 · 秘术冲拳".into(),
                        summary: "搭配历史胜率 62.0% · 532 场".into(),
                        ids: vec![10],
                        partners: "秘术冲拳".into(),
                        statistic: "两符文搭配胜率\n62.0% · 532 场".into(),
                        detail: "合成组合参考".into(),
                    };
                    reference.current_combos[0] = true;
                    reference.routes[0] = vec![reference_route_fixture(
                        crate::stage_cards::RouteKind::Current,
                        &[10],
                        "秘术冲拳",
                        Some((0.62, 532)),
                    )];
                    scene.reference = std::sync::Arc::new(reference);
                } else if variant == "context-override" {
                    use fuze_data::{
                        contextual_advice::{self, Candidate},
                        decision_evidence::Rate,
                    };
                    let mut reference = (*original_reference).clone();
                    scene.cards[0].score = Some(0.95);
                    scene.cards[1].title = "任务：沃格勒特的巫师帽".into();
                    let candidates: [Candidate; 3] = std::array::from_fn(|i| Candidate {
                        id: scene.cards[i].id,
                        score: scene.cards[i].score,
                        stages: [Some(Rate {
                            value: [0.6, 0.8, 0.4][i],
                            games: Some(10000),
                            wins: None,
                        }); 4],
                        ..Default::default()
                    });
                    reference.decisions = contextual_advice::decide(&candidates).into();
                    let names = scene
                        .cards
                        .iter()
                        .filter_map(|c| Some((c.id?, c.title.clone())))
                        .collect();
                    for i in 0..3 {
                        reference.reasons[i] =
                            crate::stage_cards::reason_text(&reference.decisions[i], &names);
                        reference.stage_summary[i] =
                            crate::stage_cards::stage_text(&reference.decisions[i]);
                        reference.values[i] =
                            std::array::from_fn(|_| format!("{:.1}%", [60., 80., 40.][i]));
                        reference.samples[i] = std::array::from_fn(|_| "10000".into());
                    }
                    reference_candidate_stages(&mut reference, &candidates);
                    scene.reference = std::sync::Arc::new(reference);
                } else if variant == "future-route" {
                    let mut reference = (*original_reference).clone();
                    reference.combos[0] = fuze_worker_host::augment_combos::Reference {
                        heading: "后续留意 · 很长的待选符文甲 + 待选符文乙 + 待选符文丙".into(),
                        summary: "该搭配历史胜率 42.0% · 120 场 · 少样本".into(),
                        ids: vec![1004, 1011, 12317],
                        partners: "很长的待选符文甲 + 待选符文乙 + 待选符文丙".into(),
                        statistic: "后续路线历史胜率\n42.0% · 120 场 · 少样本".into(),
                        detail: "合成三项缺失前置；所有ID与缺失数均须直显。".into(),
                    };
                    reference.combo_alternatives[0] = 7;
                    reference.combos[1] = fuze_worker_host::augment_combos::Reference {
                        heading: "后续留意 · 回归基本功".into(),
                        summary: "该搭配历史胜率 62.0% · 532 场".into(),
                        ids: vec![1004],
                        partners: "回归基本功".into(),
                        statistic: "后续路线历史胜率\n62.0% · 532 场".into(),
                        detail: "合成单前置路线：回归基本功；无图标时仍须保留可读名称。".into(),
                    };
                    reference.combo_alternatives[1] = 9;
                    reference.combo_secondary[0] = "另后续 · 小蜜蜂！！！".into();
                    reference.combo_secondary[1] = "另后续 · 无限循环往复".into();
                    reference.routes[0] = vec![
                        reference_route_fixture(
                            crate::stage_cards::RouteKind::Future,
                            &[1004, 1011, 12317],
                            "很长的待选符文甲等3项",
                            Some((0.42, 120)),
                        ),
                        reference_route_fixture(
                            crate::stage_cards::RouteKind::Future,
                            &[3086],
                            "小蜜蜂！！！",
                            None,
                        ),
                    ];
                    reference.routes[1] = vec![
                        reference_route_fixture(
                            crate::stage_cards::RouteKind::Future,
                            &[1004],
                            "回归基本功",
                            Some((0.62, 532)),
                        ),
                        reference_route_fixture(
                            crate::stage_cards::RouteKind::Future,
                            &[1388],
                            "无限循环往复",
                            None,
                        ),
                    ];
                    let future_target = |id, name: &str| crate::stage_cards::RouteTarget {
                        id,
                        name: name.into(),
                        icon: match id {
                            1004 => {
                                "https://cdn.dtodo.cn/hextech/augment-icons/backtobasics_large.png"
                            }
                            1011 => {
                                "https://cdn.dtodo.cn/hextech/augment-icons/canttouchthis_large.png"
                            }
                            _ => "",
                        }
                        .into(),
                    };
                    reference.future_targets[0] = vec![
                        future_target(1004, "回归基本功"),
                        future_target(1011, "你摸不到"),
                        future_target(12317, "潘朵拉的盒子"),
                        future_target(3086, "小蜜蜂！！！"),
                    ];
                    reference.future_targets[1] = vec![
                        future_target(1004, "回归基本功"),
                        future_target(1388, "无限循环往复"),
                    ];
                    scene.reference = std::sync::Arc::new(reference);
                } else if variant == "stage-contrast" {
                    let source = reference_contrast_fixture(scene.cards.each_ref().map(|c| c.id));
                    scene.reference = std::sync::Arc::new(reference_view_fixture_with_source(
                        &scene.cards,
                        Some(source),
                    ));
                } else if variant == "cross-hero-route" || variant == "cross-hero-long-route" {
                    use fuze_data::combination_routes::{Index, Route};
                    let mut reference = (*original_reference).clone();
                    let candidate = scene.cards[0].id.ok_or("route-fixture-id")?;
                    let mut index = Index {
                        dataset: "16.20".into(),
                        patch: "16.20".into(),
                        date: "2026-10-16".into(),
                        data_path: "data/16.20-20261016-000000000000".into(),
                        champions: 2,
                        rows: vec![
                            Route {
                                members: vec![candidate, 1004],
                                champions: vec![17, 157],
                            },
                            Route {
                                members: vec![candidate, 1388],
                                champions: vec![17],
                            },
                        ],
                    };
                    let mut names = std::collections::HashMap::from([
                        (1004, "回归基本功".into()),
                        (1388, "无限循环往复".into()),
                    ]);
                    if variant == "cross-hero-long-route" {
                        index.rows = vec![
                            Route {
                                members: vec![candidate, 90001, 90002, 90003],
                                champions: vec![17],
                            },
                            Route {
                                members: vec![candidate, 90004, 90005, 90006],
                                champions: vec![157],
                            },
                        ];
                        for id in 90001..=90006 {
                            names.insert(id, format!("非常长的合成强化目标名称{id}"));
                        }
                    }
                    let evidence = fuze_worker_host::cross_hero_routes::evaluate(
                        Some(&index),
                        4,
                        "16.20",
                        "16.20",
                        &[],
                        candidate,
                    )
                    .ok_or("route-fixture-evidence")?;
                    reference.cross_hero[0] = Some(fuze_worker_host::cross_hero_routes::present(
                        &evidence, &names,
                    ));
                    reference.routes[0] = evidence
                        .routes
                        .iter()
                        .take(2)
                        .map(|route| {
                            let ids = if route.missing.is_empty() {
                                &route.required
                            } else {
                                &route.missing
                            };
                            let partners = ids
                                .iter()
                                .map(|id| {
                                    names
                                        .get(id)
                                        .cloned()
                                        .unwrap_or_else(|| format!("强化 #{id}"))
                                })
                                .collect::<Vec<_>>()
                                .join(" + ");
                            reference_route_fixture(
                                crate::stage_cards::RouteKind::CrossHero,
                                ids,
                                &partners,
                                None,
                            )
                        })
                        .collect();
                    scene.reference = std::sync::Arc::new(reference);
                } else if variant == "mechanism-notice" {
                    scene.cards[0].id = Some(12317);
                    scene.cards[0].title = "潘朵拉的盒子".into();
                    scene.cards[1].id = Some(1011);
                    scene.cards[1].title = "你摸不到".into();
                    let mut reference = reference_view_fixture(&scene.cards);
                    let owned = [(1004, "回归基本功".into())];
                    for i in 0..2 {
                        reference.mechanisms[i] = fuze_data::mechanism_reference::notice(
                            scene.cards[i].id.unwrap(),
                            &owned,
                            "16.22",
                        );
                    }
                    scene.reference = std::sync::Arc::new(reference);
                }
                // Review visible labels and numbers, not the legacy diagnostics
                // deliberately omitted from the production card.
                review_visible_reference_layout(&scene)
                    .map_err(|error| format!("contextual-layout:{variant}:{error}"))?;
                let partial = variant == "partial";
                let height = scene.base_height() * dpi / 96;
                let bitmap = imaging.CreateBitmap(
                    width,
                    height,
                    &GUID_WICPixelFormat32bppPBGRA,
                    WICBitmapCacheOnLoad,
                )?;
                let target = scene.factory.CreateWicBitmapRenderTarget(&bitmap, &props)?;
                let surface = Surface::new(&scene, &target)?;
                surface.draw(&scene, &target, partial)?;
                let mut pixels = vec![0u8; (width * height * 4) as usize];
                bitmap.CopyPixels(std::ptr::null(), width * 4, &mut pixels)?;
                for p in pixels.chunks_exact_mut(4) {
                    p.swap(0, 2);
                }
                image::save_buffer(
                    output.join(format!("direct-{dpi}-{variant}.png")),
                    &pixels,
                    width,
                    height,
                    image::ColorType::Rgba8,
                )?;
            }
            scene.cards = original;
            scene.icons = original_icons;
            scene.reference = original_reference;
            cases.push(serde_json::json!({"dpi":dpi,"render":crate::telemetry::samples(&timings)}));
        }
        let before = GetForegroundWindow();
        let mut native = OwnWindow::new(true)?;
        let corners = crate::window_style::review(native.hwnd.0)?;
        let mut timings = Vec::new();
        native.state.draw(native.hwnd)?;
        for _ in 0..24 {
            let at = Instant::now();
            native.state.draw(native.hwnd)?;
            timings.push(at.elapsed().as_secs_f64() * 1000.);
        }
        // Explicit cache recreation is not actual driver/device-loss coverage.
        native.state.surface = None;
        native.state.target = None;
        native.state.draw(native.hwnd)?;
        let styles = GetWindowLongPtrW(native.hwnd, GWL_EXSTYLE) as u32;
        let visible = IsWindowVisible(native.hwnd).as_bool();
        let foreground_unchanged = before == GetForegroundWindow();
        let cpu_start = crate::telemetry::cpu_ms();
        let start = Instant::now();
        let paints = native.state.paints;
        while start.elapsed().as_millis() < 800 {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, Some(native.hwnd), 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let cpu_end = crate::telemetry::cpu_ms();
        let cpu_delta = if cpu_start >= 0. && cpu_end >= cpu_start {
            Some(cpu_end - cpu_start)
        } else {
            None
        };
        let required = WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0;
        let flags = styles & required == required;
        if visible || !flags || native.state.error {
            return Err("hidden window invariant failed".into());
        }
        Ok(
            serde_json::json!({"offscreen_renderer":"wic_software_directwrite","title_corpus_checked":names.len(),"max_title_height":max_title_height,"title_font_size":20,"cases":cases,"corners":corners,"native_hidden":{"backend":native.state.backend,"render":crate::telemetry::samples(&timings),"noactivate_toolwindow_topmost":flags,"visible":visible,"foreground_unchanged_observed":foreground_unchanged,"idle_wall_ms":start.elapsed().as_secs_f64()*1000.,"idle_process_cpu_ms":cpu_delta,"idle_paints":native.state.paints-paints,"resource_recreation":true},"real_device_loss_verified":false,"live_overlay_verified":false}),
        )
    }
}
pub fn interactive() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let _com = Com::new()?;
    let window = OwnWindow::new(true)?;
    unsafe {
        let _ = ShowWindow(window.hwnd, SW_SHOWNOACTIVATE);
        while IsWindow(Some(window.hwnd)).as_bool() {
            let mut message = MSG::default();
            let status = GetMessageW(&mut message, None, 0, 0).0;
            if status == -1 {
                return Err(windows::core::Error::from_win32().into());
            }
            if status == 0 {
                break;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    Ok(())
}
