#!/usr/bin/env python3
"""Standalone Unsloth LoRA + DPO trainer for CutLoop per-channel Taste Adapters.

Usage:
    python -m core.learning.unsloth_runner --channel my-channel --base-model unsloth/Qwen3-14B-unsloth-bnb-4bit
Requires optional dependencies: pip install unsloth trl datasets
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path

from ..vault.store import channel_vault_dir


def main() -> None:
    parser = argparse.ArgumentParser(description="Train a per-channel CutLoop Editor LoRA via Unsloth DPO")
    parser.add_argument("--channel", required=True, help="Channel slug inside vault/channels/")
    parser.add_argument("--base-model", default="unsloth/Qwen3-14B-unsloth-bnb-4bit")
    parser.add_argument("--epochs", type=int, default=2)
    parser.add_argument("--lr", type=float, default=5e-6)
    parser.add_argument("--export-gguf", action="store_true", help="Also export merged GGUF for Ollama/LM Studio")
    args = parser.parse_args()

    cdir = channel_vault_dir(args.channel)
    dpo_file = cdir / "datasets" / "editor_dpo.jsonl"
    if not dpo_file.exists():
        raise SystemExit(f"No DPO dataset found at {dpo_file}. Review & critique clips in CutLoop Studio first.")

    rows = [json.loads(l) for l in dpo_file.read_text(encoding="utf-8").splitlines() if l.strip()]
    if len(rows) < 5:
        raise SystemExit(f"Found only {len(rows)} preference pairs; collect at least 15-50 pairs before LoRA training.")

    try:
        from datasets import Dataset
        from trl import DPOConfig, DPOTrainer
        from unsloth import FastLanguageModel, PatchDPOTrainer
    except ImportError as exc:
        raise SystemExit(f"Missing training dependencies ({exc}). Run: pip install unsloth trl datasets")

    PatchDPOTrainer()
    model, tokenizer = FastLanguageModel.from_pretrained(
        model_name=args.base_model,
        max_seq_length=4096,
        load_in_4bit=True,
    )
    model = FastLanguageModel.get_peft_model(
        model,
        r=16,
        lora_alpha=16,
        lora_dropout=0,
        target_modules=["q_proj", "k_proj", "v_proj", "o_proj", "gate_proj", "up_proj", "down_proj"],
    )

    ds = Dataset.from_list(
        [{"prompt": r["prompt"], "chosen": r["chosen"], "rejected": r["rejected"]} for r in rows]
    )
    out_dir = cdir / "datasets" / "lora_adapter"
    trainer = DPOTrainer(
        model=model,
        ref_model=None,
        processing_class=tokenizer,
        train_dataset=ds,
        args=DPOConfig(
            output_dir=str(out_dir),
            num_train_epochs=args.epochs,
            per_device_train_batch_size=1,
            gradient_accumulation_steps=4,
            learning_rate=args.lr,
            bf16=True,
            logging_steps=1,
            optim="adamw_8bit",
        ),
    )
    trainer.train()
    model.save_pretrained(str(out_dir))
    tokenizer.save_pretrained(str(out_dir))
    print(f"Saved channel LoRA adapter to {out_dir}")
    if args.export_gguf:
        model.save_pretrained_gguf(str(out_dir / "gguf"), tokenizer, quantization_method="q4_k_m")
        print(f"Exported GGUF to {out_dir / 'gguf'}")


if __name__ == "__main__":
    main()
