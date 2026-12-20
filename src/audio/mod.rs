std::thread::spawn(move || {
         let mut worker = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
             MicVadWorker::new(worker_state.clone(), worker_phrase_tx.clone(), sample_rate)
         })) {
             Ok(w) => w,
             Err(payload) => {
                 let msg = payload
                     .downcast_ref::<&str>()
                     .copied()
                     .or_else(|| payload.downcast_ref::<String>().map(|s| s.as_str()))
                     .unwrap_or("unknown panic");
                 let short: String = msg.chars().take(60).collect();
                 worker_state.set_mic_status(&format!("Silero err ({}) -> RMS", short));
                 MicVadWorker {
                     state: worker_state.clone(),
                     tx: worker_phrase_tx,
                     sample_rate,
                     silero: None,
                     resampler: Resampler16k::new(sample_rate),
                     resamp_buf: VecDeque::with_capacity(2048),
                     pre_roll: VecDeque::new(),
                     buffer: Vec::new(),
                     speaking: false,
                     silence_windows: 0,
                     voiced_windows: 0,
                     silence_frames: 0,
                     voiced_frames: 0,
                 }
             }
         };

         while let Ok(msg) = worker_rx.recv() {
             match msg {
                 MicMsg::Reset => worker.reset_all(),
                 MicMsg::Audio(chunk) => {
                     let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                         worker.process_chunk(chunk);
                     }));
                     if res.is_err() {
                         worker.silero = None;
                         worker.reset_all();
                         worker
                             .state
                             .set_mic_status("Silero упал в работе -> резерв RMS");
                     }
                 }
             }
         }
     });
