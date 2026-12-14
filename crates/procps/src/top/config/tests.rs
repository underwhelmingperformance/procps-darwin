// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{io::Write, time::Duration};

use pretty_assertions::assert_eq;
use rstest::rstest;

use super::{Config, Invalid};
use crate::top::{
    fields::Field,
    filters::Filters,
    options::{CpuMode, Graph, Options, Scale, Window, WindowFlags},
    parser,
};

#[test]
fn a_save_updates_the_selected_window_and_the_live_delay() -> Result<(), Invalid> {
    let mut expected = Config::decode(&linux(b'o'))?;
    let mut options = Options::from(expected.clone());
    options.window.sort = Field::Footprint;
    options.summary_scale = Scale::Kibibytes;
    let delay = Duration::from_millis(375);
    expected.windows[2].window.sort = Field::Footprint;
    expected.summary_scale = Scale::Kibibytes;
    expected.delay = delay;
    let bytes = Config::for_save(&options, delay).encode();
    assert_eq!(Config::decode(&bytes)?, expected);
    Ok(())
}

#[test]
fn darwin_v1_round_trips_every_setting() {
    let mut saved = Config {
        current: 3,
        alternate: true,
        cpu_mode: CpuMode::Solaris,
        delay: Duration::new(1_234, 1_234_567),
        summary_scale: Scale::Exbibytes,
        task_scale: Scale::Pebibytes,
        fixed_widest: -1,
        zero_suppress: true,
        tics_scaled: 6,
        trailing: b"\nfilter\t\xff\n\nfile\tA\t/path\0".to_vec(),
        ..Config::default()
    };
    assert_eq!(saved.windows[0].window, Window::default());
    for (i, window) in saved.windows.iter_mut().enumerate() {
        window.window.fields.reverse();
        window.window.fields[i].1 = true;
        window.window.sort = window.window.fields[i].0;
    }
    let second = &mut saved.windows[1];
    second.name = b"\xff".to_vec();
    second.window.flags = WindowFlags::from_bits_retain(0xff00_0123);
    second.window.max_tasks = 42;
    second.window.graph_cpus = Graph::Numbers;
    second.window.double_up = 7;
    second.window.combine_cpus = 12;
    second.colours = [-1, 255, 100, 30, 99];
    second.core_types = 3;
    second.cores_vs_cpus = true;
    second.window.swap_off = 2;
    let bytes = saved.encode();
    assert!(bytes.windows(b"Darwin v1".len()).any(|w| w == b"Darwin v1"));
    assert!(
        bytes
            .split(|&b| b == b'\n')
            .nth(1)
            .expect("header")
            .starts_with(b"Id:D,")
    );
    assert!(bytes.ends_with(&saved.trailing));
    assert_eq!(Config::decode(&bytes), Ok(saved));
}

fn linux(id: u8) -> Vec<u8> {
    let mut file = format!(
        "ignored\nId:{}, Mode_altscr=1, Mode_irixps=0, Delay_time=2.5, Curwin=2\n",
        char::from(id)
    )
    .into_bytes();
    for name in ["A", "BC", "DEF", "GHI"] {
        write!(file, "{name}\tfieldscur=").expect("write name");
        match id {
            b'a' => file.extend_from_slice(b"BAcdefghijklmnopqrstuvwxyz"),
            b'f'..=b'j' => {
                let last = match id {
                    b'f' | b'g' => b'[',
                    b'h' | b'i' => b'j',
                    _ => b'z',
                };
                file.extend([0xa5].into_iter().chain(b'&'..=last));
            }
            _ => {
                file.extend_from_slice(b"75\n");
                for i in 1..81 {
                    write!(file, " {}", 74 + 2 * i).expect("field");
                }
                file.extend_from_slice(b" 237 251 -1 999");
            }
        }
        file.extend_from_slice(b"\n\twinflags=66073, sortindx=3, maxtasks=23");
        if id >= b'k' {
            file.extend_from_slice(b", graph_cpus=0, graph_mems=1, double_up=2, combine_cpus=4");
            if id < b'n' {
                file.extend_from_slice(b", core_types=2, cores_vs_cpus=1");
            }
        }
        file.extend_from_slice(b"\n\tsummclr=1, msgsclr=2, headclr=3, taskclr=-1");
        if id >= b'm' {
            file.extend_from_slice(b", task_xy=255");
        }
        if id >= b'n' {
            file.extend_from_slice(b", core_types=2, cores_vs_cpus=1");
        }
        if id >= b'o' {
            file.extend_from_slice(b", swap_off=2");
        }
        file.push(b'\n');
    }
    file
}

const INSPECTIONS: &[u8] = b"\npipe\tTrace\tcommand %d\nfile\tA\t/path\xff\0";

#[test]
fn config_osel_imports_all_windows_and_write_rcfile_saves_in_list_order() -> Result<(), Invalid> {
    let mut file = linux(b'o');
    file.extend_from_slice(
        b"Fixed_widest=0, Summ_mscale=2, Task_mscale=1, Zero_suppress=0, Tics_scaled=0\n",
    );
    let section = b"\nbegin: saved other filter data -------------------\n\
        window #0, osel_tot=1\n\ttype=111,\tfilter=PID>1\n\
        window #1, osel_tot=1\n\ttype=79,\tfilter=USER=Alice\n\
        window #2, osel_tot=2\n\ttype=111,\tfilter=!COMMAND=a b=\xff \n\ttype=79,\tfilter=S=S\n\
        window #3, osel_tot=1\n\ttype=79,\tfilter=PID>1\n\
        end  : saved other filter data -------------------\n";
    file.extend_from_slice(section);
    file.extend_from_slice(INSPECTIONS);
    let config = Config::decode(&file)?;
    assert_eq!(config.trailing, INSPECTIONS);
    assert_eq!(
        config
            .windows
            .each_ref()
            .map(|saved| saved.window.filters.entries().collect::<Vec<_>>()),
        [
            vec![(false, b"PID>1".as_slice())],
            vec![(true, b"USER=Alice".as_slice())],
            vec![
                (false, b"!COMMAND=a b=\xff ".as_slice()),
                (true, b"S=S".as_slice())
            ],
            vec![(true, b"PID>1".as_slice())],
        ]
    );
    let bytes = config.encode();
    assert_eq!(
        &bytes[bytes.len() - section.len() - INSPECTIONS.len()..],
        [section.as_slice(), INSPECTIONS].concat()
    );
    assert_eq!(Config::decode(&bytes)?, config);

    let mut options = Options::from(config.clone());
    options
        .window
        .filters
        .add(true, b"ARCH=arm64")
        .expect("Darwin filter");
    let saved = Config::for_save(&options, options.delay).encode();
    let mut expected = config;
    expected.windows[2].window.clone_from(&options.window);
    assert_eq!(Config::decode(&saved)?, expected);
    Ok(())
}

#[test]
fn write_rcfile_removes_the_last_filter_block_but_keeps_inspections() -> Result<(), Invalid> {
    let mut file = linux(b'o');
    file.extend_from_slice(
        b"\nbegin: saved other filter data -------------------\n\
        window #2, osel_tot=1\n\ttype=111,\tfilter=COMMAND=x\n\
        end  : saved other filter data -------------------\n",
    );
    file.extend_from_slice(INSPECTIONS);
    let mut options = Options::from(Config::decode(&file)?);
    assert_eq!(options.window.filters.entries().len(), 1);
    options.window.filters = Filters::default();
    let mut expected = Config::decode(&linux(b'o'))?;
    expected.trailing = INSPECTIONS.to_vec();
    assert_eq!(
        Config::for_save(&options, options.delay).encode(),
        expected.encode()
    );
    Ok(())
}

#[rstest]
#[case(b"window #4, osel_tot=0\n")]
#[case(b"window #1, osel_tot=-1\n")]
#[case(b"window #2, osel_tot=2\n\ttype=79,\tfilter=S=S\n")]
#[case(b"window #2, osel_tot=1\n\ttype=79,\tfilter=UNKNOWN=x\n")]
#[case(b"window #2, osel_tot=1\n\ttype=999,\tfilter=PID=2\n")]
#[case(b"window #0, osel_tot=1\n\ttype=79,\tfilter=PID=1\n")]
#[case(b"window #2, osel_tot=1\n\ttype=111,\tfilter=COMMAND=x\0y\n")]
#[case(b"window #2, osel_tot=1\n\ttype=111,\tfilter=\n")]
#[case(b"future record\xff\n")]
fn config_osel_preserves_an_unrecognised_block_as_opaque_bytes(
    #[case] record: &[u8],
) -> Result<(), Invalid> {
    let mut file = linux(b'o');
    let mut expected = Config::decode(&file)?;
    expected.trailing.extend_from_slice(
        b"\nbegin: saved other filter data -------------------\n\
        window #0, osel_tot=1\n\ttype=111,\tfilter=PID=1\n",
    );
    expected.trailing.extend_from_slice(record);
    expected
        .trailing
        .extend_from_slice(b"end  : saved other filter data -------------------\n");
    expected.trailing.extend_from_slice(INSPECTIONS);
    file.extend_from_slice(&expected.trailing);
    let mut imported = Config::decode(&file)?;
    assert_eq!(imported, expected);
    assert_eq!(Config::decode(&imported.encode())?, expected);
    imported.windows[2]
        .window
        .filters
        .add(false, b"COMMAND=job")
        .expect("new filter");
    let saved = imported.encode();
    assert!(saved.ends_with(&expected.trailing));
    assert_eq!(Config::decode(&saved)?, imported);
    Ok(())
}

#[rstest]
fn linux_versions(
    #[values(b'a', b'f', b'g', b'h', b'i', b'j', b'k', b'l', b'm', b'n', b'o')] id: u8,
) {
    let mut file = linux(id);
    file.extend_from_slice(b"Fixed_widest=99, Summ_mscale=4, Task_mscale=2, Zero_suppress=1, Tics_scaled=5\n\n\xffinspect\n");
    let config = Config::decode(&file).expect("supported version");
    assert_eq!(
        config.delay,
        parser::delay(2.005).expect("five milliseconds")
    );
    assert_eq!(
        (config.alternate, config.cpu_mode, config.current),
        (true, CpuMode::Solaris, 2)
    );
    assert_eq!(
        (
            config.fixed_widest,
            config.summary_scale,
            config.task_scale,
            config.zero_suppress,
            config.tics_scaled
        ),
        (99, Scale::Pebibytes, Scale::Gibibytes, true, 5)
    );
    assert_eq!(config.trailing, b"\n\xffinspect\n");
    for (saved, default) in config.windows.iter().zip(Config::default().windows) {
        let w = &saved.window;
        assert_eq!(w.fields.len(), 88);
        assert_eq!(&w.fields[81..], &Window::default().fields[81..]);
        assert_eq!(w.max_tasks, 23);
        if id == b'a' {
            assert_eq!(
                &w.fields[..4],
                &[
                    (Field::Ppid, true),
                    (Field::Pid, true),
                    (Field::Ruser, false),
                    (Field::Euid, false)
                ]
            );
            assert_eq!(w.sort, Field::Euid);
            assert_eq!(w.flags.bits(), 0x2_021c);
        } else {
            assert_eq!(w.sort, Field::Euser);
            assert_eq!(
                w.fields,
                Field::ALL
                    .into_iter()
                    .map(|field| (field, field == Field::Pid))
                    .collect::<Vec<_>>()
            );
            assert_eq!(w.flags.bits(), if id == b'f' { 0x3_0219 } else { 0x1_0219 });
        }
        assert_eq!(
            saved.colours,
            [
                1,
                2,
                3,
                -1,
                if id >= b'm' { 255 } else { default.colours[4] }
            ]
        );
        if id >= b'k' {
            assert_eq!(&saved.reserved[..4], &[237, 251, -1, 999]);
            assert_eq!(
                (saved.core_types, saved.cores_vs_cpus, saved.window.swap_off),
                (2, true, if id == b'o' { 2 } else { 0 })
            );
            assert_eq!(
                (w.graph_cpus, w.graph_memory, w.double_up, w.combine_cpus),
                (Graph::Numbers, Graph::Bars, 2, 4)
            );
        } else {
            assert_eq!(
                (w.graph_cpus, w.graph_memory, w.double_up),
                (default.window.graph_cpus, default.window.graph_memory, 1)
            );
        }
    }
    assert_eq!(Config::decode(&config.encode()), Ok(config));
}

#[rstest]
#[case("Id:o", "Id:b", Invalid::File)]
#[case("Id:o", "Id:D", Invalid::File)]
#[case("Id:o", "Id:p", Invalid::File)]
#[case("Mode_altscr=1", "Mode_altscr=2", Invalid::File)]
#[case("Mode_irixps=0", "Mode_irixps=-1", Invalid::File)]
#[case("Delay_time=2.5", "Delay_time=-1.5", Invalid::File)]
#[case("Curwin=2", "Curwin=4", Invalid::File)]
#[case("fieldscur=75", "fieldscur=236", Invalid::Window(1))]
#[case("fieldscur=75", "fieldscur=76", Invalid::Window(1))]
#[case("BC\t", "ABCD\t", Invalid::Window(2))]
#[case("DEF\tfieldscur=75", "DEF\tfieldscur=0", Invalid::Window(3))]
#[case("GHI\tfieldscur=75", "GHI\tfieldscur=1", Invalid::Window(4))]
#[case("sortindx=3", "sortindx=81", Invalid::Window(1))]
#[case("maxtasks=23", "maxtasks=-1", Invalid::Window(1))]
#[case("graph_cpus=0", "graph_cpus=3", Invalid::Window(1))]
#[case("double_up=2", "double_up=8", Invalid::Window(1))]
#[case("combine_cpus=4", "combine_cpus=-4", Invalid::Window(1))]
#[case("summclr=1", "summclr=-2", Invalid::Window(1))]
#[case("task_xy=255", "task_xy=256", Invalid::Window(1))]
#[case("core_types=2", "core_types=4", Invalid::Window(1))]
#[case("cores_vs_cpus=1", "cores_vs_cpus=2", Invalid::Window(1))]
#[case("swap_off=2", "swap_off=3", Invalid::Window(1))]
fn config_wins_reports_the_first_invalid_entry(
    #[case] original: &str,
    #[case] replacement: &str,
    #[case] expected: Invalid,
) {
    let file = String::from_utf8(linux(b'o')).expect("ASCII fixture");
    let changed = file.replacen(original, replacement, 1);
    assert_eq!(Config::decode(changed.as_bytes()), Err(expected));
}

#[test]
fn configs_file_keeps_missing_globals_and_resets_out_of_range_values() {
    let mut file = linux(b'o');
    let mut expected = Config::decode(&file).expect("optional globals");
    assert_eq!(
        (expected.summary_scale, expected.task_scale),
        (Scale::Gibibytes, Scale::Mebibytes)
    );
    file.extend_from_slice(b"Fixed_widest=513, Summ_mscale=6");
    expected.summary_scale = Scale::Kibibytes;
    assert_eq!(Config::decode(&file), Ok(expected.clone()));
    file.extend_from_slice(b", Task_mscale=5, Zero_suppress=-1, Tics_scaled=7");
    expected.task_scale = Scale::Kibibytes;
    assert_eq!(Config::decode(&file), Ok(expected));
}

#[test]
fn darwin_v1_requires_both_the_version_and_the_complete_record() {
    let saved = Config::default();
    let file = saved.encode();
    assert_eq!(Config::decode(&file), Ok(saved));
    let text = String::from_utf8(file).expect("ASCII defaults");
    assert_eq!(
        Config::decode(text.replace("Darwin v1", "Darwin v2").as_bytes()),
        Err(Invalid::File)
    );
    let (truncated, _) = text.split_once("Fixed_widest").expect("globals");
    assert_eq!(Config::decode(truncated.as_bytes()), Err(Invalid::File));
}

#[test]
fn def_rcfile_has_four_distinct_windows() {
    let config = Config::default();
    assert_eq!(
        config.windows.each_ref().map(|saved| (
            saved.name.as_slice(),
            saved.window.sort,
            saved.colours,
            saved.window.graph_cpus,
            saved.window.flags.contains(WindowFlags::SHOW_FOREST)
        )),
        [
            (
                b"Def".as_slice(),
                Field::Cpu,
                [1, 1, 3, -1, 1],
                Graph::Blocks,
                true
            ),
            (
                b"Job".as_slice(),
                Field::Pid,
                [6, 6, 7, -1, 6],
                Graph::Bars,
                false
            ),
            (
                b"Mem".as_slice(),
                Field::Memory,
                [5, 5, 4, -1, 5],
                Graph::Bars,
                false
            ),
            (
                b"Usr".as_slice(),
                Field::Euser,
                [3, 3, 2, -1, 3],
                Graph::Bars,
                false
            ),
        ]
    );
    for saved in config.windows {
        let mut fields = saved
            .window
            .fields
            .iter()
            .map(|&(field, _)| field)
            .collect::<Vec<_>>();
        fields.sort_unstable();
        assert_eq!(fields, Field::ALL);
        assert_eq!(saved.reserved, (236..=272).step_by(2).collect::<Vec<_>>());
    }
}
