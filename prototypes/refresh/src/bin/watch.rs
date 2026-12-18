// 파일을 쓴 뒤 운영체제가 변경을 알려 줄 때까지 걸리는 시간을 잰다. 갱신 시간에서 색인보다 앞선 부분이다.
// 사용: watch <폴더>   내려받은 저장소가 아니라 따로 만든 폴더를 준다. 그 안에 파일 하나를 만들어 고쳐 쓴다.
use std::{
    env, fs,
    sync::mpsc,
    thread::sleep,
    time::{Duration, Instant},
};

use notify::{RecursiveMode, Watcher};

const ROUNDS: usize = 30;

fn main() {
    let dir = env::args().nth(1).expect("폴더");
    fs::create_dir_all(&dir).expect("폴더 만들기");
    let dir = fs::canonicalize(dir).expect("폴더");
    let file = dir.join("watched.ts");
    fs::write(&file, "export const a = -1;\n").expect("쓰기");

    let (sender, events) = mpsc::channel();
    let mut watcher = notify::recommended_watcher(sender).expect("감시 시작");
    watcher.watch(&dir, RecursiveMode::Recursive).expect("감시 시작");
    // 감시가 자리 잡고 앞선 쓰기의 알림이 지나가기를 기다린다.
    sleep(Duration::from_millis(500));
    while events.try_recv().is_ok() {}

    let mut times = Vec::new();
    for round in 0..ROUNDS {
        let started = Instant::now();
        fs::write(&file, format!("export const a = {round};\n")).expect("쓰기");
        loop {
            match events.recv_timeout(Duration::from_secs(5)) {
                Ok(Ok(event)) if event.paths.contains(&file) => break,
                Ok(_) => {}
                Err(_) => panic!("5초 안에 알림이 오지 않음"),
            }
        }
        times.push(started.elapsed());
        sleep(Duration::from_millis(200));
        while events.try_recv().is_ok() {}
    }
    times.sort();
    let ms = |duration: Duration| format!("{:.1}", duration.as_secs_f64() * 1000.0);
    println!(
        "파일 쓰기부터 변경 알림까지 ({ROUNDS}번): 중앙값 {}ms, 가장 빠름 {}ms, 가장 느림 {}ms",
        ms(times[ROUNDS / 2]),
        ms(times[0]),
        ms(times[ROUNDS - 1])
    );
}
