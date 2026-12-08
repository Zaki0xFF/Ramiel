use ramiel::{Button, DmgPalette, Emulator, Model, Options};
use std::path::Path;

/// Minimal ROM: mixes joypad reads into WRAM forever, so state depends on input.
fn synthetic_rom(cgb: bool, program: &[u8]) -> Vec<u8> {
    let mut rom = vec![0u8; 0x8000];
    rom[0x100..0x104].copy_from_slice(&[0x00, 0xC3, 0x50, 0x01]); // NOP; JP 0x0150
    rom[0x134..0x138].copy_from_slice(b"TEST");
    rom[0x143] = if cgb { 0x80 } else { 0x00 };
    rom[0x150..0x150 + program.len()].copy_from_slice(program);
    rom
}

const INPUT_LOOP: [u8; 15] = [
    0x3E, 0x20, // LD A,0x20 (select D-pad)
    0xE0, 0x00, // LDH (0x00),A
    0xF0, 0x00, // loop: LDH A,(0x00)
    0x21, 0x00, 0xC0, // LD HL,0xC000
    0x86, // ADD A,(HL)
    0x77, // LD (HL),A
    0x23, // INC HL
    0x34, // INC (HL)
    0x18, 0xF5, // JR loop
];

fn emulator() -> Emulator {
    Emulator::new(synthetic_rom(false, &INPUT_LOOP), Options::default()).unwrap()
}

fn fingerprint(emu: &Emulator) -> (Vec<u8>, Vec<u32>, u64) {
    (emu.wram().to_vec(), emu.frame_buffer().to_vec(), emu.total_cycles())
}

fn play(emu: &mut Emulator, frames: u32) {
    for f in 0..frames {
        emu.set_button(Button::Right, f % 7 < 3);
        emu.set_button(Button::Down, f % 5 == 0);
        emu.run_frame();
    }
}

#[test]
fn emulation_is_deterministic() {
    let mut a = emulator();
    let mut b = emulator();
    play(&mut a, 120);
    play(&mut b, 120);
    assert_eq!(fingerprint(&a), fingerprint(&b));
}

#[test]
fn input_changes_state() {
    let mut a = emulator();
    let mut b = emulator();
    play(&mut a, 30);
    b.run_frames(30);
    assert_ne!(a.wram(), b.wram());
}

#[test]
fn snapshot_restore_replays_identically() {
    let mut emu = emulator();
    play(&mut emu, 60);
    let snap = emu.snapshot();
    play(&mut emu, 60);
    let first = fingerprint(&emu);
    emu.restore(&snap);
    assert_eq!(emu.frame_count(), 60);
    play(&mut emu, 60);
    assert_eq!(fingerprint(&emu), first);
}

#[test]
fn save_state_roundtrip_through_bytes() {
    let mut emu = emulator();
    play(&mut emu, 45);
    let state = emu.save_state();
    play(&mut emu, 45);
    let expected = fingerprint(&emu);

    let mut other = emulator();
    other.load_state(&state).unwrap();
    play(&mut other, 45);
    assert_eq!(fingerprint(&other), expected);
}

#[test]
fn save_state_rejects_other_rom() {
    let state = emulator().save_state();
    let mut rom = synthetic_rom(false, &INPUT_LOOP);
    rom[0x14E] = 0x12; // different global checksum
    let mut other = Emulator::new(rom, Options::default()).unwrap();
    assert!(other.load_state(&state).is_err());
    assert!(other.load_state(b"garbage").is_err());
}

#[test]
fn disabling_render_does_not_change_game_state() {
    let mut a = emulator();
    let mut b = emulator();
    b.set_render(false);
    play(&mut a, 60);
    play(&mut b, 60);
    assert_eq!(a.wram(), b.wram());
    assert_eq!(a.total_cycles(), b.total_cycles());
}

#[test]
fn frames_are_70224_cycles() {
    let mut emu = emulator();
    emu.run_frames(2); // settle on a frame boundary
    let start = emu.total_cycles();
    emu.run_frames(10);
    let per_frame = (emu.total_cycles() - start) as f64 / 10.0;
    assert!((per_frame - 70224.0).abs() < 24.0, "{per_frame}");
}

#[test]
fn emulators_run_in_parallel_threads() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Emulator>();
    assert_send_sync::<ramiel::Snapshot>();

    let handles: Vec<_> = (0..4)
        .map(|_| {
            std::thread::spawn(|| {
                let mut emu = emulator();
                play(&mut emu, 60);
                emu.wram().to_vec()
            })
        })
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert!(results.windows(2).all(|w| w[0] == w[1]));
}

#[test]
fn model_selection() {
    let dmg_rom = synthetic_rom(false, &INPUT_LOOP);
    let cgb_rom = synthetic_rom(true, &INPUT_LOOP);
    let opts = |model| Options { model, ..Options::default() };
    assert!(!Emulator::new(dmg_rom.clone(), opts(Model::Auto)).unwrap().is_cgb());
    assert!(!Emulator::new(dmg_rom, opts(Model::Cgb)).unwrap().is_cgb());
    assert!(Emulator::new(cgb_rom.clone(), opts(Model::Auto)).unwrap().is_cgb());
    assert!(!Emulator::new(cgb_rom.clone(), opts(Model::Dmg)).unwrap().is_cgb());
    let emu = Emulator::new(cgb_rom, opts(Model::Auto)).unwrap();
    assert_eq!(emu.cpu().registers.a, 0x11); // CGB identifies itself via A
}

#[test]
fn cgb_double_speed_switch() {
    let program = [
        0x3E, 0x01, // LD A,1
        0xE0, 0x4D, // LDH (KEY1),A   ; arm speed switch
        0x10, 0x00, // STOP
        0x21, 0x00, 0xC0, // LD HL,0xC000
        0x34, // loop: INC (HL)
        0x18, 0xFD, // JR loop
    ];
    let mut emu = Emulator::new(synthetic_rom(true, &program), Options::default()).unwrap();
    emu.run_frames(2);
    assert_eq!(emu.read(0xFF4D) & 0x80, 0x80);
    // In double speed the CPU does twice the work per frame
    let a = emu.read(0xC000);
    emu.run_frame();
    let per_frame = emu.read(0xC000).wrapping_sub(a) as u32;
    let start = emu.total_cycles();
    emu.run_frame();
    assert!((emu.total_cycles() - start).abs_diff(70224) < 24);
    // INC (HL) + JR = 3 + 3 M-cycles = 24 CPU cycles; 70224 * 2 / 24 = 5852 per frame (mod 256)
    assert_eq!(per_frame, 5852 % 256);
}

#[test]
fn cgb_wram_and_vram_banking() {
    let mut emu = Emulator::new(synthetic_rom(true, &[0x18, 0xFE]), Options::default()).unwrap();
    for bank in 1..8u8 {
        emu.write(0xFF70, bank);
        emu.write(0xD000, bank * 10);
    }
    for bank in 1..8u8 {
        emu.write(0xFF70, bank);
        assert_eq!(emu.read(0xD000), bank * 10);
    }
    emu.write(0xFF70, 0); // bank 0 selects bank 1
    assert_eq!(emu.read(0xD000), 10);

    emu.write(0xFF4F, 1);
    emu.write(0x8000, 0xAB);
    emu.write(0xFF4F, 0);
    assert_eq!(emu.read(0x8000), 0x00);
    assert_eq!(emu.vram(1)[0], 0xAB);
}

#[test]
fn cgb_general_purpose_dma() {
    let mut emu = Emulator::new(synthetic_rom(true, &[0x18, 0xFE]), Options::default()).unwrap();
    for i in 0..32u16 {
        emu.write(0xC000 + i, i as u8 + 1);
    }
    emu.write(0xFF51, 0xC0);
    emu.write(0xFF52, 0x00);
    emu.write(0xFF53, 0x10); // 0x9000
    emu.write(0xFF54, 0x00);
    emu.write(0xFF55, 0x01); // 2 blocks, general purpose
    assert_eq!(emu.read(0xFF55), 0xFF);
    assert_eq!(emu.vram(0)[0x1000..0x1020], (1..=32).collect::<Vec<u8>>()[..]);
}

#[test]
fn gray_frame_helpers() {
    let opts = Options { dmg_palette: DmgPalette::Gray, ..Options::default() };
    let mut emu = Emulator::new(synthetic_rom(false, &INPUT_LOOP), opts).unwrap();
    emu.run_frames(2);
    assert_eq!(emu.frame_gray().len(), 160 * 144);
    let (small, w, h) = emu.frame_gray_scaled(4);
    assert_eq!((w, h, small.len()), (40, 36, 40 * 36));
    assert!(small.iter().all(|&p| p == 255)); // blank BG with palette 0xFC => colour 0 white
}

// ---- Test ROMs (skipped when not present) ----------------------------------

fn rom_if_present(path: &str) -> Option<Vec<u8>> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
    match std::fs::read(&p) {
        Ok(d) => Some(d),
        Err(_) => {
            eprintln!("skipping: {} not found", p.display());
            None
        }
    }
}

fn run_blargg(rom: Vec<u8>, model: Model) -> String {
    let mut emu = Emulator::new(rom, Options { model, render: false, ..Options::default() }).unwrap();
    for _ in 0..4000 {
        emu.run_frame();
        let out = emu.serial_output();
        if out.contains("Passed all tests") || out.contains("Failed") {
            break;
        }
    }
    emu.serial_output().to_string()
}

#[test]
fn blargg_cpu_instrs_dmg_and_cgb() {
    let Some(rom) = rom_if_present("roms/cpu_instrs.gb") else { return };
    for model in [Model::Dmg, Model::Cgb] {
        let out = run_blargg(rom.clone(), model);
        assert!(out.contains("Passed all tests"), "{model:?}: {out}");
    }
}

/// FNV-1a over the frame buffer.
fn frame_hash(emu: &Emulator) -> u64 {
    emu.frame_buffer().iter().fold(0xcbf29ce484222325u64, |h, &p| {
        (h ^ p as u64).wrapping_mul(0x100000001b3)
    })
}

fn acid_hash(rom: &str) -> Option<u64> {
    let rom = rom_if_present(rom)?;
    let opts = Options { dmg_palette: DmgPalette::Gray, ..Options::default() };
    let mut emu = Emulator::new(rom, opts).unwrap();
    emu.run_frames(120);
    Some(frame_hash(&emu))
}

// Golden hashes of frames verified pixel-identical to the official reference
// images with tools/compare_png.py.
const DMG_ACID2_HASH: u64 = 0xf5552c0463b10ffe;
const CGB_ACID2_HASH: u64 = 0x06d0860d71ec1ddc;

#[test]
fn acid2_frames_match_reference() {
    if let Some(h) = acid_hash("testroms/acid/dmg-acid2.gb") {
        assert_eq!(h, DMG_ACID2_HASH, "dmg-acid2 hash {h:#018x}");
    }
    if let Some(h) = acid_hash("testroms/acid/cgb-acid2.gbc") {
        assert_eq!(h, CGB_ACID2_HASH, "cgb-acid2 hash {h:#018x}");
    }
}
