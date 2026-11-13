use super::{Invocation, Packed};

pub(super) fn run(name: &str, snapshot: &Invocation) -> Result<Packed, Vec<u8>> {
    let mut answer = Packed {
        words: vec![0x50434d44, 1, 0, 0],
        heap: Vec::new(),
    };
    let local = name.rsplit('/').next().unwrap_or(name);
    match local
        .strip_prefix("native-null-")
        .or_else(|| local.strip_prefix("native-"))
        .unwrap_or(local)
    {
        "spin" => loop {
            std::hint::spin_loop();
        },
        "next-word-line" => {
            let text =
                std::str::from_utf8(&snapshot.text).map_err(|_| b"Invalid UTF-8".to_vec())?;
            let mut byte = snapshot.byte as usize;
            for _ in 0..snapshot.prefix.max(1) {
                let next = text[byte..].find('\n').map(|at| byte + at + 1);
                let Some(next) = next else {
                    break;
                };
                let mut found = None;
                let mut start = next;
                for line in text[next..].split_inclusive('\n') {
                    if line.chars().any(char::is_alphanumeric) {
                        found = Some(start);
                        break;
                    }
                    start += line.len();
                }
                if let Some(next) = found {
                    byte = next;
                }
            }
            answer.words[2] = 1;
            answer.words.extend_from_slice(&[
                1,
                snapshot.window as u32,
                (snapshot.window >> 32) as u32,
                snapshot.generation as u32,
                (snapshot.generation >> 32) as u32,
                byte as u32,
                0,
                2,
            ]);
        }
        "fold-depth" => {
            answer.words[2] = 1;
            answer.words[3] = snapshot.nodes.len() as u32;
            answer.words.extend_from_slice(&[
                2,
                snapshot.buffer as u32,
                (snapshot.buffer >> 32) as u32,
                snapshot.outline_generation as u32,
                (snapshot.outline_generation >> 32) as u32,
                0,
                snapshot.nodes.len() as u32,
                0,
            ]);
            for (index, node) in snapshot.nodes.iter().enumerate() {
                answer.words.extend_from_slice(&[
                    index as u32,
                    u32::from(node.depth >= snapshot.prefix.max(1) as u32),
                ]);
            }
        }
        _ => return Err(b"Unknown fixture command".to_vec()),
    }
    let message = format!("Command {local}: effects applied");
    let at = 4 + 8 * answer.words[2] as usize;
    answer
        .words
        .splice(at..at, [0, 0, 0, 0, 0, 0, message.len() as u32, 0]);
    answer.words[2] += 1;
    answer.heap.extend_from_slice(message.as_bytes());
    Ok(answer)
}
