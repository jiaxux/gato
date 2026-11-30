// @vitest-environment jsdom

import { useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render } from "@testing-library/react";
import { NumberField, SliderField, TextField } from "../FormFields";

afterEach(cleanup);

describe("FormFields", () => {
  describe("TextField", () => {
    it("does not revert characters typed after pressing Enter while focused", () => {
      const commits: string[] = [];
      function Harness() {
        const [val, setVal] = useState("init");
        return (
          <TextField
            label="Command"
            value={val}
            onChange={(next) => {
              commits.push(next);
              setVal(next);
            }}
          />
        );
      }

      const { container } = render(<Harness />);
      const input = container.querySelector('input[type="text"]') as HTMLInputElement;

      fireEvent.focus(input);
      fireEvent.change(input, { target: { value: "abc" } });
      fireEvent.keyDown(input, { key: "Enter" });
      expect(commits).toEqual(["abc"]);
      expect(input.value).toBe("abc");

      // Continue typing without blurring/re-focusing.
      fireEvent.change(input, { target: { value: "abcd" } });
      expect(input.value).toBe("abcd");

      fireEvent.blur(input);
      expect(commits).toEqual(["abc", "abcd"]);
    });

    it("syncs external value updates when not focused", () => {
      const onChange = vi.fn();
      const { container, rerender } = render(<TextField label="Name" value="first" onChange={onChange} />);
      const input = container.querySelector('input[type="text"]') as HTMLInputElement;
      expect(input.value).toBe("first");

      rerender(<TextField label="Name" value="second" onChange={onChange} />);
      expect(input.value).toBe("second");
    });
  });

  describe("NumberField", () => {
    it("does not revert digits typed after pressing Enter while focused", () => {
      const commits: number[] = [];
      function Harness() {
        const [val, setVal] = useState(5);
        return (
          <NumberField
            label="Timeout"
            value={val}
            min={1}
            max={100}
            onChange={(next) => {
              commits.push(next);
              setVal(next);
            }}
          />
        );
      }

      const { container } = render(<Harness />);
      const input = container.querySelector('input[type="number"]') as HTMLInputElement;

      fireEvent.focus(input);
      fireEvent.change(input, { target: { value: "12" } });
      fireEvent.keyDown(input, { key: "Enter" });
      expect(commits).toEqual([12]);
      expect(input.value).toBe("12");

      fireEvent.change(input, { target: { value: "123" } });
      expect(input.value).toBe("123");
      // Out of max (100): pressing Enter does not commit 123.
      fireEvent.keyDown(input, { key: "Enter" });
      expect(commits).toEqual([12]);

      fireEvent.change(input, { target: { value: "42" } });
      fireEvent.blur(input);
      expect(commits).toEqual([12, 42]);
    });

    it("does not emit 0 when cleared to empty string and blurred or Enter-pressed", () => {
      const onChange = vi.fn();
      const { container } = render(<NumberField label="Minutes" value={15} min={1} max={60} onChange={onChange} />);
      const input = container.querySelector('input[type="number"]') as HTMLInputElement;

      fireEvent.focus(input);
      fireEvent.change(input, { target: { value: "" } });
      fireEvent.keyDown(input, { key: "Enter" });
      expect(onChange).not.toHaveBeenCalled();

      fireEvent.blur(input);
      expect(onChange).not.toHaveBeenCalled();
      expect(input.value).toBe("15");
    });

    it("rejects values below min or above max", () => {
      const onChange = vi.fn();
      const { container } = render(<NumberField label="Count" value={10} min={5} max={20} onChange={onChange} />);
      const input = container.querySelector('input[type="number"]') as HTMLInputElement;

      fireEvent.focus(input);
      fireEvent.change(input, { target: { value: "2" } });
      fireEvent.blur(input);
      expect(onChange).not.toHaveBeenCalled();
      expect(input.value).toBe("10");

      fireEvent.focus(input);
      fireEvent.change(input, { target: { value: "99" } });
      fireEvent.blur(input);
      expect(onChange).not.toHaveBeenCalled();
      expect(input.value).toBe("10");
    });
  });

  describe("SliderField", () => {
    it("defers onChange until pointerUp during a drag instead of firing every tick", () => {
      const onChange = vi.fn();
      const { container } = render(
        <SliderField label="Volume" value={1.0} min={0.1} max={1.5} step={0.1} onChange={onChange} />,
      );
      const slider = container.querySelector('input[type="range"]') as HTMLInputElement;

      fireEvent.pointerDown(slider);
      fireEvent.change(slider, { target: { value: "0.8" } });
      fireEvent.change(slider, { target: { value: "0.6" } });
      fireEvent.change(slider, { target: { value: "0.4" } });
      expect(onChange).not.toHaveBeenCalled();
      expect(slider.value).toBe("0.4");

      fireEvent.pointerUp(slider);
      expect(onChange).toHaveBeenCalledTimes(1);
      expect(onChange).toHaveBeenCalledWith(0.4);
    });

    it("commits immediately on non-drag change events (keyboard / programmatic)", () => {
      const onChange = vi.fn();
      const { container } = render(
        <SliderField label="Volume" value={1.0} min={0.1} max={1.5} step={0.1} onChange={onChange} />,
      );
      const slider = container.querySelector('input[type="range"]') as HTMLInputElement;

      fireEvent.change(slider, { target: { value: "0.7" } });
      expect(onChange).toHaveBeenCalledTimes(1);
      expect(onChange).toHaveBeenCalledWith(0.7);
    });
  });
});
